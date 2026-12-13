//! Signed self-updates. The release page has update.json: {version (the hidden build number), name, notes,
//! sha256, size, url, sig}, where url is the release's ProToolSetup.exe. The signature (Ed25519) covers the
//! build number and the Setup's hash and size, so neither the file nor the number can be swapped. The app is
//! taken out of the checked Setup. Only a newer build number counts as an update.
//! (Builds 2-5 read latest.json, which pointed at a separate ProTool.exe; that file is no longer published.)

use crate::server::{plan_err, App, PlanError, APP_BUILD, APP_VERSION};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

const UPDATE_REPO: &str = "hoqf/pro-tool-rust";
/// Public half of the release signing key (the private half never leaves the publisher's PC).
const UPDATE_PUBKEY: &str = "hpIycSM4/tqt8HYRsH9K3nVcW2ZkPTDfLrHeEjheoyw=";
pub const CAN_UPDATE: bool = !cfg!(debug_assertions);   // only the release build replaces itself

/// The checked, newer update (set by check, used by install).
static FOUND: Mutex<Option<Value>> = Mutex::new(None);
static BUSY: Mutex<bool> = Mutex::new(false);

fn manifest_url() -> String {
    std::env::var("PT_UPDATE_URL").unwrap_or_else(|_| format!("https://github.com/{UPDATE_REPO}/releases/latest/download/update.json"))
}

/// Build numbers are plain whole numbers; anything else counts as 0 (older than every build).
fn build_number(v: &Value) -> u64 {
    match v {
        Value::Number(n) => n.as_u64().unwrap_or(0),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// The exact text the signature covers.
fn signed_message(m: &Value) -> String {
    format!("pro-tool-update\n{}\n{}\n{}", crate::settings::as_text(&m["version"]), m["sha256"].as_str().unwrap_or(""), m["size"].as_u64().unwrap_or(0))
}

fn verify(m: &Value, pubkey: &str) -> Result<(), String> {
    let bad = || "the update isn't signed by the publisher, so it was ignored".to_string();
    let key: [u8; 32] = B64.decode(pubkey).ok().and_then(|k| k.try_into().ok()).ok_or("this copy has no update key")?;
    let key = VerifyingKey::from_bytes(&key).map_err(|_| "this copy has no update key")?;
    let sig: [u8; 64] = B64.decode(m["sig"].as_str().unwrap_or("")).ok().and_then(|s| s.try_into().ok()).ok_or_else(bad)?;
    key.verify(signed_message(m).as_bytes(), &Signature::from_bytes(&sig)).map_err(|_| bad())
}

/// The version name to show ("" = none).
fn shown_name(m: &Value) -> String {
    let name = m.get("name").map(crate::settings::as_text).unwrap_or_else(|| crate::settings::as_text(&m["version"]));
    if name.len() <= 20 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') { name } else { String::new() }
}

pub fn check() -> Value {
    let res = (|| -> Result<Value, String> {
        let url = format!("{}?t={}", manifest_url(), crate::scan::now_secs() as u64);   // always the newest, not a cached copy
        let (status, body) = crate::accounts::get(&url, None, 12)?;
        if status == 404 {
            return Ok(json!({"available": false, "version": APP_VERSION, "notes": ""}));   // nothing published yet
        }
        if status != 200 {
            return Err(format!("HTTP {status}"));
        }
        let m: Value = serde_json::from_str(&body).map_err(|_| "the update info isn't valid".to_string())?;
        for k in ["version", "sha256", "size", "url", "sig"] {
            if m.get(k).is_none() {
                return Err(format!("update info is missing '{k}'"));
            }
        }
        verify(&m, UPDATE_PUBKEY)?;
        let newer = build_number(&m["version"]) > APP_BUILD;
        let notes: String = m.get("notes").map(crate::settings::as_text).unwrap_or_default().chars().take(2000).collect();
        let out = json!({"available": newer, "version": shown_name(&m), "notes": notes});
        *FOUND.lock().unwrap_or_else(|e| e.into_inner()) = newer.then_some(m);
        Ok(out)
    })();
    match res {
        Ok(mut v) => {
            v["ok"] = json!(true);
            v["current"] = json!(APP_VERSION);
            v
        }
        Err(e) => json!({"ok": false, "error": format!("Couldn't check for updates: {e}"), "current": APP_VERSION}),
    }
}

/// Download the newer exe, check it is exactly the signed file, put it in place of this one and restart.
/// The running exe is renamed to .old (a running exe can be renamed, not overwritten) and deleted next start.
pub fn install(app: &App) -> Result<Value, PlanError> {
    let mut busy = BUSY.try_lock().map_err(|_| plan_err("Update", "Already updating."))?;
    if *busy {
        return Err(plan_err("Update", "Already updating."));
    }
    if app.scan.running() {
        return Err(plan_err("Update", "Stop the scan first, then update."));
    }
    let m = FOUND.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or_else(|| plan_err("Update", "Check for updates first."))?;
    if !CAN_UPDATE {
        return Err(plan_err("Update", "Updates install into the release build. This copy is a development build."));
    }
    *busy = true;
    let res = download_and_swap(&m).map_err(|e| plan_err("Update", e));
    *busy = false;
    let exe = res?;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));           // let the page get its answer first
        let mut args: Vec<String> = std::env::args().skip(1).filter(|a| a != "--after-update").collect();
        args.push("--after-update".into());
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(args);
        if let Some(dir) = exe.parent() {
            cmd.current_dir(dir);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0000_0008 | 0x0000_0200);      // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
        }
        crate::tray::remove();
        let _ = cmd.spawn();
        std::process::exit(0);
    });
    Ok(json!({"ok": true, "version": shown_name(&m)}))
}

fn download_and_swap(m: &Value) -> Result<PathBuf, String> {
    let fail = |e: String| format!("The update couldn't be installed: {e}");
    let exe = std::env::current_exe().map_err(|e| fail(e.to_string()))?;
    let (new, old) = (exe.with_extension("exe.new"), exe.with_extension("exe.old"));
    let url = m["url"].as_str().unwrap_or("");
    let mut r = crate::accounts::agent().get(url).config().timeout_global(Some(Duration::from_secs(120))).build().call().map_err(|e| fail(e.to_string()))?;
    let want = m["size"].as_u64().unwrap_or(0);
    let mut setup = Vec::new();
    r.body_mut().with_config().limit(want + 1).reader().read_to_end(&mut setup).map_err(|e| fail(e.to_string()))?;
    let hash: String = Sha256::digest(&setup).iter().map(|b| format!("{b:02x}")).collect();
    if setup.len() as u64 != want || Some(hash.as_str()) != m["sha256"].as_str() {
        return Err("The download didn't match the signed update, so it wasn't installed. Try again later.".into());
    }
    let app = crate::payload::app_in(&setup).ok_or("The update's Setup doesn't contain the app, so it wasn't installed.")?;
    std::fs::write(&new, app).map_err(|e| { let _ = std::fs::remove_file(&new); fail(e.to_string()) })?;
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&exe, &old).map_err(|e| fail(e.to_string()))?;            // step the running copy aside...
    if let Err(e) = std::fs::rename(&new, &exe) {                             // ...and put the new one in its place
        let _ = std::fs::rename(&old, &exe);                                    // couldn't: put the old one back
        return Err(fail(e.to_string()));
    }
    Ok(exe)
}

/// After an update: remove the previous exe (it may take a moment to be released).
pub fn cleanup_old_exe() {
    let Ok(exe) = std::env::current_exe() else { return };
    let old = exe.with_extension("exe.old");
    std::thread::spawn(move || {
        for _ in 0..30 {
            if !old.exists() || std::fs::remove_file(&old).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_names() {
        assert_eq!((build_number(&json!("12")), build_number(&json!(3)), build_number(&json!("2.3.1"))), (12, 3, 0));
        assert_eq!(shown_name(&json!({"version": "5", "name": "Pro"})), "Pro");
        assert_eq!(shown_name(&json!({"version": "5", "name": "<b>hi</b>"})), "");
        assert_eq!(shown_name(&json!({"version": "5"})), "5");
    }

    #[test]
    fn signature_must_match() {
        // signed with a throwaway test key (not the release key)
        let pubkey = "qO6Q8ArESHidsRG+joO822fHwllznpw1EphdHSzDD24=";
        let mut m = json!({"version": "7", "sha256": "ab", "size": 10, "url": "x",
            "sig": "Uwk0A1TFfABodhvhR8yt+iJIMAadaP4PBJxc81M2i7VmDPMtTlOnBUM3hCEeK0s8612/vSpeygEWrrz4x7zyAg=="});
        assert!(verify(&m, pubkey).is_ok());
        assert!(verify(&m, UPDATE_PUBKEY).is_err());   // signed by someone else
        m["version"] = json!("8");                     // a changed build number breaks it
        assert!(verify(&m, pubkey).is_err());
        m["version"] = json!("7");
        m["size"] = json!(11);                         // so does a changed size
        assert!(verify(&m, pubkey).is_err());
    }
}
