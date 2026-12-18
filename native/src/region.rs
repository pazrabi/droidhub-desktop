use crate::{
    input::Lease,
    usb::{Device, Session},
};
use serde_json::{json, Value};
use std::sync::LazyLock;
static REGIONS: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("../regions.json")).unwrap());
pub fn supported(region: &str) -> bool {
    REGIONS.get(region).is_some()
}
fn matches_locale(actual: &str, wanted: &str) -> bool {
    let language = wanted.split('-').next().unwrap();
    actual
        .split(',')
        .next()
        .unwrap_or("")
        .trim()
        .replace('_', "-")
        .to_ascii_lowercase()
        .starts_with(&format!("{language}-"))
}

fn configure(
    region: &str,
    mut command: impl FnMut(&str, Option<&str>) -> Result<String, &'static str>,
) -> Result<(), &'static str> {
    let profile = REGIONS.get(region).ok_or("INVALID_REGION")?;
    let tz = profile["timezone"].as_str().unwrap();
    let locale = profile["locale"].as_str().unwrap();
    let clock = profile["clock"].as_str().unwrap();
    let timezone_ok = |current: &str| {
        profile["allowed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|zone| zone == current)
    };
    type CommandFn<'a> = dyn FnMut(&str, Option<&str>) -> Result<String, &'static str> + 'a;
    let read_locale = |cmd: &mut CommandFn<'_>| -> Result<String, &'static str> {
        for key in [
            "settings get system system_locales",
            "getprop persist.sys.locale",
            "getprop ro.product.locale",
        ] {
            let text = cmd(key, None)?;
            if !text.is_empty() && text != "null" {
                return Ok(text);
            }
        }
        Ok(String::new())
    };
    if !timezone_ok(&command("getprop persist.sys.timezone", None)?) {
        command(
            "settings put global auto_time_zone 0",
            Some("timezone_auto"),
        )?;
        command(
            &format!("cmd alarm set-timezone {tz}"),
            Some("timezone_set"),
        )?;
    }
    if !matches_locale(&read_locale(&mut command)?, locale) {
        command(
            &format!("settings put system system_locales {locale}"),
            Some("locale_set"),
        )?;
    }
    if command("settings get system time_12_24", None)? != clock {
        command(
            &format!("settings put system time_12_24 {clock}"),
            Some("clock_set"),
        )?;
    }
    if !timezone_ok(&command("getprop persist.sys.timezone", None)?)
        || !matches_locale(&read_locale(&mut command)?, locale)
        || command("settings get system time_12_24", None)? != clock
    {
        return Err("ENV_MISMATCH");
    }
    Ok(())
}

pub(crate) fn apply(
    device: &Device<'_>,
    region: &str,
    session: &Session,
    lease: &Lease,
    cancelled: impl Fn() -> bool,
) -> Result<(), &'static str> {
    configure(region, |cmd, action| {
        if cancelled() {
            return Err("CANCELLED");
        }
        session.check()?;
        let intent = action
            .map(|a| lease.begin(a))
            .transpose()
            .map_err(|_| "INPUT_JOURNAL_FAILED")?;
        let output = device.execute(&format!("exec:{cmd}"), false, Some(session));
        if let Some(id) = intent {
            if !matches!(&output,Ok(data) if data.iter().all(u8::is_ascii_whitespace)) {
                return Err("INPUT_OUTCOME_UNKNOWN");
            }
            lease
                .finish(&id, "confirmed")
                .map_err(|_| "INPUT_OUTCOME_UNKNOWN")?;
        }
        session.check()?;
        let bytes = output?;
        Ok(String::from_utf8_lossy(&bytes).trim().to_owned())
    })
}

pub(crate) fn run(
    serial: &str,
    online: bool,
    mut action: impl FnMut(&str) -> Result<(), &'static str>,
    mut progress: impl FnMut(&[Value]) -> Result<(), String>,
) -> Result<Value, String> {
    let mut result = json!({"device_id":serial,"route":"usb","steps":[],"safe_retry":false});
    for step in ["transport", "env_setup", "network_preflight"] {
        if step == "network_preflight" && !online {
            break;
        }
        let code = action(step).err();
        let status = match code {
            None => "succeeded",
            Some("CANCELLED") => "cancelled",
            _ => "failed",
        };
        let row = json!({"id":step,"status":status,"code":code});
        if code.is_none() {
            progress(std::slice::from_ref(&row))?;
        }
        result["steps"].as_array_mut().unwrap().push(row);
        result["step"] = json!(step);
        result["status"] = json!(status);
        result["code"] = json!(code);
        if code.is_some() {
            return Ok(result);
        }
        result["last_ok_step"] = json!(step);
    }
    result["safe_retry"] = json!(true);
    Ok(result)
}

pub(crate) fn verify_country(
    path: &std::path::Path,
    serial: &str,
    region: &str,
    mut read: impl FnMut(&str) -> Result<Vec<u8>, &'static str>,
) -> Result<(), &'static str> {
    use crate::network_profile::{external, load, network_id, proxy, vpn_owners, V2BOX};
    use crate::phone::{internet_validated, vpn_active};
    use zeroize::Zeroizing;
    const UNKNOWN: &str = "NETWORK_UNVERIFIED";
    let profile = load(path, serial).map_err(|_| UNKNOWN)?;
    // curl on Android can ignore a system HTTP proxy. Never probe through an
    // unverified route, even when a previous observation has the right country.
    let snapshot =
        |read: &mut dyn FnMut(&str) -> Result<Vec<u8>, &'static str>| -> Result<_, &'static str> {
            let net = read("network")?;
            let id = network_id(&net)
                .and_then(|v| v.parse::<u64>().ok())
                .ok_or(UNKNOWN)?;
            if internet_validated(&net) != Some(true) {
                return Err(UNKNOWN);
            }
            let config = Zeroizing::new(read("proxy_settings")?);
            if proxy(&config).map_err(|_| UNKNOWN)?.0.is_some() {
                return Err(UNKNOWN);
            }
            let vpn = vpn_active(&net).ok_or(UNKNOWN)?;
            match profile.mode.as_str() {
                "" => {}
                "direct" if !vpn => {}
                "vless_cascade" if vpn => {
                    let raw = read("vpn_owner")?;
                    let owners = vpn_owners(std::str::from_utf8(&raw).ok());
                    if owners.len() != 1 || !owners.contains(V2BOX) {
                        return Err(UNKNOWN);
                    }
                }
                _ => return Err(UNKNOWN),
            }
            Ok((id, vpn, config))
        };
    let before = snapshot(&mut read)?;
    let raw = Zeroizing::new(read("public_ip")?);
    let exit = external(&raw).map_err(|_| UNKNOWN)?;
    if snapshot(&mut read)? != before || load(path, serial).map_err(|_| UNKNOWN)? != profile {
        return Err(UNKNOWN);
    }
    if exit.cc == region {
        Ok(())
    } else {
        Err("NETWORK_COUNTRY_MISMATCH")
    }
}
#[test]
fn no_rewrite_if_settings_match() {
    let mut writes = 0;
    let result = configure("DE", |cmd, action| {
        if action.is_some() {
            writes += 1;
        }
        Ok(match cmd {
            "getprop persist.sys.timezone" => "Europe/Berlin",
            "settings get system system_locales" => "de_DE,en_US",
            "settings get system time_12_24" => "24",
            _ => "",
        }
        .into())
    });
    assert!(result.is_ok());
    assert_eq!(writes, 0);
    assert!(configure("other", |_, _| panic!()).is_err());
}
#[test]
fn detects_rejected_changes() {
    let mut writes = vec![];
    let result = configure("CA", |cmd, a| {
        if a.is_some() {
            writes.push(cmd.to_string());
        }
        Ok(String::new())
    });
    assert_eq!(result, Err("ENV_MISMATCH"));
    assert_eq!(writes.len(), 4);
    assert_eq!(writes[1], "cmd alarm set-timezone America/Toronto");
}

#[cfg(test)]
mod tests {
    use super::*;
    const NET:&str="Active default network: 100\nCurrent Networks:\n  NetworkAgentInfo{network{100} nc{Transports: WIFI Capabilities: INTERNET&VALIDATED} lp{DnsAddresses: [ /1.1.1.1 ]}}\nStatus:\n";
    const OFF: &str = "null\n:0\nnull\nnull\nnull\nopportunistic\n";
    const GEO: &str = r#"{"ip":"203.0.113.8","country":"de","private":"hidden"}"#;
    fn response(key: &str) -> Vec<u8> {
        match key {
            "network" => NET,
            "proxy_settings" => OFF,
            "public_ip" => GEO,
            _ => panic!("unexpected request"),
        }
        .as_bytes()
        .to_vec()
    }

    #[test]
    fn fresh_country_result_is_private_and_does_not_create_storage() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("network-module.sqlite3");
        for (region, status) in [("DE", "succeeded"), ("PL", "failed")] {
            let mut keys = vec![];
            let mut events = vec![];
            let result = run(
                "A",
                true,
                |step| {
                    if step != "network_preflight" {
                        return Ok(());
                    }
                    verify_country(&db, "A", region, |key| {
                        keys.push(key.to_owned());
                        Ok(response(key))
                    })
                },
                |steps| {
                    events.extend_from_slice(steps);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(
                keys,
                [
                    "network",
                    "proxy_settings",
                    "public_ip",
                    "network",
                    "proxy_settings"
                ]
            );
            assert_eq!(result["status"], status);
            assert_eq!(result["step"], "network_preflight");
            assert_eq!(events[0]["id"], "transport");
            assert_eq!(events[1]["id"], "env_setup");
            if status == "failed" {
                assert_eq!(result["last_ok_step"], "env_setup");
                assert_eq!(result["code"], "NETWORK_COUNTRY_MISMATCH");
                assert_eq!(result["safe_retry"], false);
            }
            assert_eq!(
                crate::reports::clean_steps(&result["steps"]).unwrap().len(),
                3
            );
            for raw in ["203.0.113", "hidden", "1.1.1.1", "opportunistic"] {
                assert!(!result.to_string().contains(raw));
            }
        }
        assert!(!db.exists());
    }
    #[test]
    fn no_external_probe_on_proxy_unvalidated_network_or_invalid_profile() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db");
        for (network, settings) in [
            (NET.to_owned(), OFF.replace(":0", "host:8080")),
            (NET.replace("&VALIDATED", ""), OFF.into()),
            (NET.to_owned(), "invalid".into()),
        ] {
            assert_eq!(
                verify_country(&db, "A", "DE", |key| Ok(match key {
                    "network" => network.as_bytes().to_vec(),
                    "proxy_settings" => settings.as_bytes().to_vec(),
                    _ => panic!(),
                })),
                Err("NETWORK_UNVERIFIED")
            );
        }
        std::fs::write(&db, "broken").unwrap();
        assert_eq!(
            verify_country(&db, "A", "DE", |_| panic!()),
            Err("NETWORK_UNVERIFIED")
        );
    }
    #[test]
    fn reject_changed_network_profile_or_session_and_bad_reply() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db");
        for case in ["network", "proxy_settings", "lost", "malformed", "profile"] {
            let mut sent = false;
            let verdict = verify_country(&db, "A", "DE", |key| {
                if key == "public_ip" {
                    assert!(!sent);
                    sent = true;
                    if case == "malformed" {
                        return Ok(b"invalid".to_vec());
                    }
                    if case == "profile" {
                        rusqlite::Connection::open(&db).unwrap().execute_batch("CREATE TABLE phone_bindings(serial,mode,endpoint,expected_country,updated_at,cascade_id); INSERT INTO phone_bindings VALUES('A','direct','','DE','2','')").unwrap();
                    }
                }
                if sent && key == "network" && case == "lost" {
                    return Err("USB_SESSION_CHANGED");
                }
                if sent && key == case {
                    return Ok(if key == "network" {
                        NET.replace("100", "101")
                    } else {
                        OFF.replace("opportunistic", "off")
                    }
                    .into_bytes());
                }
                Ok(response(key))
            });
            assert_eq!(
                verdict,
                Err(if case == "lost" {
                    "USB_SESSION_CHANGED"
                } else {
                    "NETWORK_UNVERIFIED"
                })
            );
        }
    }
    #[test]
    fn disabled_cancelled_or_failed_setup_prevents_network_check() {
        for (enabled, error) in [
            (false, None),
            (true, Some("CANCELLED")),
            (true, Some("INPUT_OUTCOME_UNKNOWN")),
        ] {
            let result = run(
                "A",
                enabled,
                |step| match step {
                    "transport" => Ok(()),
                    "env_setup" => error.map_or(Ok(()), Err),
                    _ => panic!(),
                },
                |_| Ok(()),
            )
            .unwrap();
            assert_eq!(result["step"], "env_setup");
            assert_eq!(result["code"], json!(error));
            assert_eq!(result["safe_retry"], error.is_none());
        }
        assert!(run(
            "A",
            true,
            |step| {
                assert_eq!(step, "transport");
                Ok(())
            },
            |_| Err("journal".into())
        )
        .is_err());
    }
    #[test]
    fn legacy_params_and_strict_opt_in() {
        for (params, ok) in [
            (json!({"region":"US"}), true),
            (json!({"region":"DE","check_network":true}), true),
            (json!({"region":"PL","check_network":null}), false),
            (json!({"region":"DE","extra":false}), false),
        ] {
            let req = json!({"scenario":"phone_geo_setup","version":"1.0.0","params":params,"bindings":{"A":"7"}});
            assert_eq!(crate::runner::validate(&req).is_ok(), ok);
        }
    }
}
