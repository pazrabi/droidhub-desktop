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
    Repair,
}

impl Operation {
    pub fn changes_state(self) -> bool {
        matches!(self, Self::Apply | Self::Rotate | Self::Repair)
    }
}

fn cascade_endpoints(path: &Path, serial: &str) -> Option<(String, String, i64, String, i64)> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let cascade_id: String = db
        .query_row(
            "SELECT cascade_id FROM phone_bindings WHERE serial=?",
            [serial],
            |r| r.get(0),
        )
        .unwrap_or_default();
    db.query_row(
        "SELECT name, entry_host, entry_port, exit_host, exit_port
           FROM cascade_profiles
          WHERE (?1='' AND is_active=1) OR (?1<>'' AND id=?1)
          LIMIT 1",
        [cascade_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )
    .ok()
}

fn check_cascade_servers(path: &Path, serial: &str) -> Option<(String, Vec<String>)> {
    let (name, entry_host, entry_port, exit_host, exit_port) = cascade_endpoints(path, serial)?;
    let mut failures = Vec::new();
    for (label, host, port) in [
        ("Мост", entry_host.as_str(), entry_port),
        ("Выход", exit_host.as_str(), exit_port),
    ] {
        if host.trim().is_empty() {
            continue;
        }
        if let Err(reason) = super::network::measure_node(host, port) {
            failures.push(format!("{label} ({host}:{port}): {reason}"));
        }
    }
    Some((name, failures))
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
            let profile = network_profile::load(&path, serial)?;
            if profile.mode == "vless_cascade" {
                let uri = vless_uri(&path, serial)?;
                check()?;
                droidhub_core::usb::Device::new(serial, transport).apply_vless(
                    uri,
                    &dir.join("device-input"),
                    session,
                    || active() && network_profile::load(&path, serial).is_ok_and(|p| p == profile),
                )?;
                thread::sleep(Duration::from_millis(1200));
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
            let mut v2box_msg = None;
            if profile.mode == "direct" {
                let device = droidhub_core::usb::Device::new(serial, transport);
                let net_raw = device
                    .read_in_session("network", &serde_json::Value::Null, Some(session))
                    .ok();
                if net_raw
                    .as_deref()
                    .and_then(droidhub_core::phone::vpn_active)
                    == Some(true)
                {
                    check()?;
                    match device.disconnect_v2box(&dir.join("device-input"), session, || {
                        active() && network_profile::load(&path, serial).is_ok_and(|p| p == profile)
                    }) {
                        Ok(()) => {
                            thread::sleep(Duration::from_millis(1000));
                            v2box_msg =
                                Some((Level::Ok, "VPN V2Box отключён для прямого подключения."));
                        }
                        Err(e) => {
                            v2box_msg = Some((Level::Warning, e));
                        }
                    }
                }
            }
            let mut report = inspect().unwrap_or_else(Report::failure);
            report.add("Применение профиля", Level::Ok, result);
            if let Some((lvl, msg)) = v2box_msg {
                report.add("V2Box", lvl, msg);
            }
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
        Operation::Repair => {
            let dir = super::history::storage_dir();
            let path = dir.join("network-module.sqlite3");
            let mut log: Vec<(&'static str, Level, String)> = Vec::new();
            let initial = inspect()?;
            check()?;

            if !initial.can_auto_repair()
                && initial.level() <= Level::Info
                && initial.confirmed_ip.is_some()
            {
                let mut report = initial;
                report.add(
                    "Автопочинка",
                    Level::Ok,
                    "Проблем не обнаружено — маршрут и страна в норме.",
                );
                return Ok(report);
            }

            if initial.wifi_connected == Some(false) && initial.confirmed_ip.is_none() {
                let mut report = initial;
                report.add(
                    "Автопочинка",
                    Level::Error,
                    "На телефоне выключен Wi-Fi. Включите Wi-Fi и повторите починку.",
                );
                return Ok(report);
            }

            let mut changed = false;

            // 1. Отключаем строгий частный DNS, если он задан вручную и может ломать прокси/VPN.
            if initial.review_dns {
                check()?;
                match proxy::DnsPlan::prepare(serial, transport).and_then(|plan| plan.execute()) {
                    Ok(_) => {
                        log.push((
                            "Автопочинка · DNS",
                            Level::Ok,
                            "Отключён ручной частный DNS.".into(),
                        ));
                        changed = true;
                    }
                    Err(e) => {
                        log.push(("Автопочинка · DNS", Level::Warning, e.into()));
                    }
                }
            }

            // 2. Чиним системный HTTP-прокси (применяем для http_proxy или сбрасываем лишний).
            if initial.review_proxy {
                check()?;
                let action = if initial.mode == "http_proxy" {
                    proxy::Action::Apply
                } else {
                    proxy::Action::Clear
                };
                match proxy::prepare(serial, transport, action).and_then(|plan| plan.execute()) {
                    Ok(msg) => {
                        log.push(("Автопочинка · Прокси", Level::Ok, msg.into()));
                        changed = true;
                    }
                    Err(e) => {
                        log.push(("Автопочинка · Прокси", Level::Warning, e.into()));
                    }
                }
            }

            // 2.5. Если выбран режим «Без прокси (напрямую)», но V2Box ещё подключён — выключаем VPN.
            if initial.mode == "direct" && initial.needs_v2box_disconnect {
                check()?;
                let profile = network_profile::load(&path, serial)?;
                match droidhub_core::usb::Device::new(serial, transport).disconnect_v2box(
                    &dir.join("device-input"),
                    session,
                    || active() && network_profile::load(&path, serial).is_ok_and(|p| p == profile),
                ) {
                    Ok(()) => {
                        log.push((
                            "Автопочинка · V2Box",
                            Level::Ok,
                            "VPN V2Box отключён для прямого подключения (без каскада).".into(),
                        ));
                        changed = true;
                        thread::sleep(Duration::from_millis(1000));
                    }
                    Err(e) => {
                        log.push(("Автопочинка · V2Box", Level::Warning, e.into()));
                    }
                }
            }

            // 3. Для VLESS-каскада сначала проверяем серверы, затем переподключаем V2Box.
            if initial.mode == "vless_cascade"
                && (initial.needs_v2box_connect
                    || initial.ip_probe_failed
                    || initial.confirmed_ip.is_none()
                    || (initial.country_mismatch && rotation_url(&path, serial).is_err()))
            {
                check()?;
                if let Some((cascade_name, failures)) = check_cascade_servers(&path, serial) {
                    if !failures.is_empty() {
                        let mut report = initial;
                        for (title, level, msg) in log {
                            report.add(title, level, msg);
                        }
                        report.add(
                            "Автопочинка · Серверы",
                            Level::Error,
                            format!(
                                "Проблема на стороне каскада «{cascade_name}», а не телефона: {}. Выберите рабочий каскад или проверьте сервер.",
                                failures.join("; ")
                            ),
                        );
                        return Ok(report);
                    }
                    log.push((
                        "Автопочинка · Серверы",
                        Level::Ok,
                        format!("Серверы каскада «{cascade_name}» отвечают по TCP."),
                    ));
                }

                let profile = network_profile::load(&path, serial)?;
                match vless_uri(&path, serial) {
                    Ok(uri) => {
                        check()?;
                        match droidhub_core::usb::Device::new(serial, transport).apply_vless(
                            uri,
                            &dir.join("device-input"),
                            session,
                            || {
                                active()
                                    && network_profile::load(&path, serial)
                                        .is_ok_and(|p| p == profile)
                            },
                        ) {
                            Ok(()) => {
                                log.push((
                                    "Автопочинка · V2Box",
                                    Level::Ok,
                                    "Профиль передан в V2Box, VPN подключён.".into(),
                                ));
                                changed = true;
                                thread::sleep(Duration::from_millis(1500));
                            }
                            Err(e) => {
                                log.push(("Автопочинка · V2Box", Level::Error, e.into()));
                            }
                        }
                    }
                    Err(e) => {
                        log.push(("Автопочинка · V2Box", Level::Error, e.into()));
                    }
                }
            }

            // 4. Повторная проверка выхода в интернет после починки.
            let mut report = if changed { inspect()? } else { initial };

            // 5. Если IP есть, но страна не совпадает и задана ссылка смены IP — выполняем ротацию.
            if report.country_mismatch && report.confirmed_ip.is_some() {
                if let Ok(url) = rotation_url(&path, serial) {
                    check()?;
                    let profile = network_profile::load(&path, serial)?;
                    let rotated = rotate(
                        || {
                            check()?;
                            if network_profile::load(&path, serial)? != profile {
                                return Err("Привязка изменилась во время ротации.");
                            }
                            inspect()
                        },
                        || {
                            let response = hub_client::agent()
                                .get(url.as_str())
                                .header("User-Agent", "DroidHub-Rotate/1.0")
                                .call()
                                .map_err(|_| "Не удалось вызвать ссылку смены IP.")?;
                            if !response.status().is_success() {
                                return Err("Сервер смены IP вернул ошибку.");
                            }
                            Ok(())
                        },
                        || thread::sleep(Duration::from_secs(1)),
                    );
                    match rotated {
                        Ok(fresh) => {
                            report = fresh;
                            log.push((
                                "Автопочинка · Ротация IP",
                                Level::Ok,
                                "IP обновлён автоматически.".into(),
                            ));
                        }
                        Err(e) => {
                            log.push(("Автопочинка · Ротация IP", Level::Warning, e.into()));
                        }
                    }
                }
            }

            for (title, level, msg) in log {
                report.add(title, level, msg);
            }
            if report.confirmed_ip.is_some()
                && !report.country_mismatch
                && report.level() <= Level::Info
            {
                report.add(
                    "Автопочинка",
                    Level::Ok,
                    "Сеть восстановлена и готова к сценариям.",
                );
            } else {
                // Явный диагноз: проблема на стороне телефона или на стороне серверов/прокси пользователя
                let diagnosis = if report.mode.is_empty() {
                    Some(
                        "Для телефона не настроена привязка. Нажмите «Настроить…» и выберите каскад или «Без прокси (напрямую)»."
                            .to_owned(),
                    )
                } else if report.wifi_connected == Some(false) {
                    Some(
                        "Ошибка на телефоне: выключен Wi-Fi. Включите Wi-Fi на телефоне и повторите."
                            .to_owned(),
                    )
                } else if report.country_mismatch && report.confirmed_ip.is_some() {
                    Some(format!(
                        "Неверная страна выхода: получена {}, а в привязке требуется {}. Причина на стороне прокси/каскада — выберите каскад нужной страны или замените прокси.",
                        report.exit_cc, report.expected_country
                    ))
                } else if report.mode == "http_proxy" && report.confirmed_ip.is_none() {
                    let proxy_dead = network_profile::load(&path, serial).ok().and_then(|p| {
                        let (h, pt) = p.endpoint.rsplit_once(':')?;
                        let port = pt.parse::<i64>().ok()?;
                        super::network::measure_node(h, port).err()
                    });
                    if let Some(reason) = proxy_dead {
                        Some(format!(
                            "Ошибка на стороне прокси (не телефона): прокси не отвечает по TCP ({reason}). Возможно, прокси не оплачен, отключён или сменился адрес."
                        ))
                    } else {
                        Some(
                            "Ошибка на стороне прокси: сервер прокси отвечает, но не пропускает трафик. Проверьте оплату прокси, авторизацию или блокировку IP у провайдера."
                                .to_owned(),
                        )
                    }
                } else if report.mode == "vless_cascade" && report.confirmed_ip.is_none() {
                    if report.needs_v2box_connect {
                        Some(
                            "Не удалось автоматически включить V2Box. Если на экране телефона появился системный запрос разрешения VPN — нажмите «ОК» и повторите."
                                .to_owned(),
                        )
                    } else {
                        Some(
                            "Телефон и серверы каскада отвечают, но трафик не выходит в интернет через туннель. Причина на вашей стороне (сервер/прокси): возможно, конечный прокси не оплачен или отключён, неверен UUID/ключ в Xray или заблокирован выходной IP."
                                .to_owned(),
                        )
                    }
                } else if report.mode == "direct" && report.needs_v2box_disconnect {
                    Some(
                        "На телефоне всё ещё активен сторонний VPN. Отключите его вручную в настройках Android."
                            .to_owned(),
                    )
                } else if report.mode == "direct" && report.confirmed_ip.is_none() {
                    Some(
                        "Нет выхода в интернет через домашний Wi-Fi. Проверьте роутер и оплату интернета."
                            .to_owned(),
                    )
                } else {
                    None
                };
                if let Some(reason) = diagnosis {
                    report.add("Причина сбоя", Level::Error, reason);
                }
            }
            Ok(report)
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
