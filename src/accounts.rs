//! The Account page: the token in use, saved accounts, and testing them against Discord.

use crate::secrets::{Account, Secrets, MAX_ACCOUNTS};
use crate::server::{plan_err, App, PlanError};
use crate::settings::truthy;
use serde_json::{json, Map, Value};
use std::time::Duration;

pub const ME_URL: &str = "https://discord.com/api/v9/users/@me";

/// Every web request goes through Windows' own TLS and certificate store (no bundled C crypto library,
/// whose build paths would otherwise end up inside the exe).
pub fn tls() -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier).build()
}

pub fn agent() -> &'static ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| ureq::Agent::config_builder().tls_config(tls()).build().into())
}

/// A GET with a token. Returns (HTTP status, body); Err is a connection problem.
pub fn get(url: &str, token: Option<&str>, timeout: u64) -> Result<(u16, String), String> {
    let mut req = agent().get(url).header("Content-Type", "application/json");
    if let Some(t) = token {
        req = req.header("Authorization", t);
    }
    let mut r = req.config().timeout_global(Some(Duration::from_secs(timeout))).http_status_as_error(false)
        .build().call().map_err(|e| e.to_string())?;
    let status = r.status().as_u16();
    let body = r.body_mut().with_config().limit(1 << 20).read_to_string().unwrap_or_default();
    Ok((status, body))
}

/// Why Discord turned a token away, in plain words.
pub fn token_problem(status: u16, body: &str) -> String {
    if status == 401 {
        return "rejected - invalid or expired (401)".into();
    }
    let msg: String = serde_json::from_str::<Value>(body).ok()
        .and_then(|v| v.get("message").and_then(Value::as_str).map(String::from))
        .unwrap_or_default().chars().take(80).collect();
    if msg.is_empty() { "blocked (403) - the account may be locked or need verification".into() } else { format!("blocked (403): {msg}") }
}

/// Ask Discord who a token belongs to, and remember the answer on the saved account.
pub fn test_token(app: &App, token: &str) -> Value {
    let res = get(ME_URL, Some(token), 15);    // the lock isn't held while waiting on Discord
    let mut s = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
    match res {
        Ok((200, body)) => {
            let user: Value = serde_json::from_str(&body).unwrap_or_else(|_| json!({}));
            let who = user.get("username").and_then(Value::as_str).unwrap_or("?").to_string();
            s.note(&app.store, token, &user, false);
            json!({"ok": true, "msg": format!("Connected as {who}"), "name": who})
        }
        Ok((code @ (401 | 403), body)) => {
            let why = token_problem(code, &body);
            s.flag(&app.store, token, &why);
            json!({"ok": false, "msg": format!("Token not working: {why}")})
        }
        Ok((code, _)) => json!({"ok": false, "msg": format!("Couldn't test the token right now (HTTP {code}) - try again shortly")}),
        Err(e) => json!({"ok": false, "msg": format!("Connection error: {e}")}),
    }
}

fn clean_token(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or("").trim().trim_matches('"').to_string()
}

fn label_of(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or("").trim().chars().take(30).collect()
}

fn with_secrets(mut v: Value, s: &Secrets) -> Value {
    v["secrets"] = s.public();
    v
}

fn ok(msg: &str, s: &Secrets) -> Value {
    json!({"ok": true, "msg": msg, "secrets": s.public()})
}

/// The /api/token and /api/accounts/* requests.
pub fn handle(path: &str, body: &Map<String, Value>, app: &App) -> Result<Value, PlanError> {
    let store = &app.store;
    let lock = || app.secrets.lock().unwrap_or_else(|e| e.into_inner());
    match path {
        "/api/token" => {
            let tok = clean_token(body.get("token"));
            if tok.chars().any(char::is_whitespace) {
                return Err(plan_err("Token", "A token can't contain spaces."));
            }
            if let Some(r) = body.get("remember_token") {
                let mut ch = Map::new();
                ch.insert("remember_token".into(), Value::Bool(truthy(r)));
                store.patch(ch);
            }
            let mut s = lock();
            if !body.get("keep").map(truthy).unwrap_or(false) {     // keep = only re-save (e.g. "remember" was toggled)
                s.token = tok;
            }
            s.save(store);
            Ok(json!({"ok": true, "secrets": s.public()}))
        }
        "/api/token/test" => {
            let mut tok = clean_token(body.get("token"));
            if tok.is_empty() {
                tok = lock().token.clone();
            }
            if tok.is_empty() {
                return Err(plan_err("No token", "Paste a token first."));
            }
            Ok(test_token(app, &tok))
        }
        "/api/accounts/add" => {
            let mut s = lock();
            let tok = match clean_token(body.get("token")) { t if t.is_empty() => s.token.clone(), t => t };
            let label = label_of(body.get("label"));
            if tok.is_empty() {
                return Err(plan_err("Saved accounts", "Paste a token first."));
            }
            if tok.chars().any(char::is_whitespace) {
                return Err(plan_err("Saved accounts", "A token can't contain spaces."));
            }
            if let Some(a) = s.accounts.iter_mut().find(|a| a.token == tok) {
                if !label.is_empty() {
                    a.label = label;
                }
                s.save(store);
                return Ok(ok("That token is already in the list", &s));
            }
            if s.accounts.len() >= MAX_ACCOUNTS {
                return Err(plan_err("Saved accounts", format!("You can keep up to {MAX_ACCOUNTS} accounts. Remove one first.")));
            }
            let n = s.accounts.len() + 1;
            s.accounts.push(Account { label: if label.is_empty() { format!("Account {n}") } else { label }, token: tok, ..Default::default() });
            s.save(store);
            Ok(ok("Account added", &s))
        }
        "/api/accounts/use" | "/api/accounts/remove" | "/api/accounts/rename" | "/api/accounts/test" | "/api/accounts/replace" => {
            let gone = || plan_err("Saved accounts", "That account no longer exists.");
            let i = body.get("i").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
                .map(|i| i as usize).ok_or_else(gone)?;
            let mut s = lock();
            if i >= s.accounts.len() {
                return Err(gone());
            }
            let msg = match path.rsplit('/').next().unwrap_or("") {
                "use" => {
                    s.token = s.accounts[i].token.clone();
                    if app.scan.running() {
                        app.scan.add_log(&format!("Switched to account '{}'", s.accounts[i].label), "info");
                    }
                    format!("Using {}", s.accounts[i].label)
                }
                "remove" => {
                    s.accounts.remove(i);
                    "Account removed".into()
                }
                "rename" => {
                    let label = label_of(body.get("label"));
                    if label.is_empty() {
                        return Err(plan_err("Rename", "Type a label first."));
                    }
                    s.accounts[i].label = label;
                    String::new()
                }
                "replace" => {                             // new token for a saved account: keeps its label and place
                    let tok = clean_token(body.get("token"));
                    if tok.is_empty() || tok.chars().any(char::is_whitespace) {
                        return Err(plan_err("Replace token", "Paste the new token first."));
                    }
                    if s.accounts.iter().enumerate().any(|(j, b)| j != i && b.token == tok) {
                        return Err(plan_err("Replace token", "That token is already saved as another account."));
                    }
                    let old = s.accounts[i].token.clone();
                    if s.token == old {
                        s.token = tok.clone();
                    }
                    s.bad_why.remove(&old);
                    let a = &mut s.accounts[i];
                    *a = Account { label: a.label.clone(), token: tok.clone(), ..Default::default() };
                    s.save(store);                         // saved even if the test below can't reach Discord
                    drop(s);
                    let r = test_token(app, &tok);
                    return Ok(with_secrets(r, &lock()));
                }
                _ => {                                     // test
                    let tok = s.accounts[i].token.clone();
                    drop(s);
                    let r = test_token(app, &tok);
                    return Ok(with_secrets(r, &lock()));
                }
            };
            s.save(store);
            Ok(ok(&msg, &s))
        }
        "/api/accounts/remove_bad" => {
            let mut s = lock();
            let before = s.accounts.len();
            s.accounts.retain(|a| !a.bad);
            let removed = before - s.accounts.len();
            if removed > 0 {
                s.save(store);
            }
            Ok(ok(&if removed > 0 { format!("Removed {removed} failed account(s)") } else { "No failed accounts to remove".into() }, &s))
        }
        "/api/accounts/import" => {
            let mut s = lock();
            let text = body.get("text").and_then(Value::as_str).unwrap_or("");
            let mut added = 0;
            for line in text.lines().map(str::trim) {
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let (label, tok) = line.rsplit_once('|').unwrap_or(("", line));   // "label|token" or just "token"
                let tok = tok.trim().trim_matches('"');
                if tok.is_empty() || tok.chars().any(char::is_whitespace) || s.accounts.iter().any(|a| a.token == tok) {
                    continue;
                }
                if s.accounts.len() >= MAX_ACCOUNTS {
                    break;
                }
                let label: String = label.trim().chars().take(30).collect();
                let n = s.accounts.len() + 1;
                s.accounts.push(Account { label: if label.is_empty() { format!("Account {n}") } else { label }, token: tok.into(), ..Default::default() });
                added += 1;
            }
            s.save(store);
            Ok(ok(&if added > 0 { format!("Imported {added} account(s)") } else { "No new tokens found".into() }, &s))
        }
        "/api/accounts/cycle" => {
            let pick = {
                let s = lock();
                let n = s.accounts.len() as i64;
                if n == 0 {
                    return Err(plan_err("Saved accounts", "No saved accounts yet."));
                }
                let cur = s.active_index();
                let pick = (1..=n).map(|k| (cur + k).rem_euclid(n)).find(|&j| !s.accounts[j as usize].bad)
                    .unwrap_or((cur + 1).rem_euclid(n));
                if pick == cur {
                    return Err(plan_err("Saved accounts", "There is no other usable saved account."));
                }
                pick
            };
            let mut b = Map::new();
            b.insert("i".into(), json!(pick));
            handle("/api/accounts/use", &b, app)
        }
        "/api/accounts/reorder" => {
            let order: Vec<usize> = body.get("order").and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_u64).map(|i| i as usize).collect()).unwrap_or_default();
            let mut s = lock();
            if order.len() != s.accounts.len() || !{ let mut sorted = order.clone(); sorted.sort_unstable(); sorted == (0..s.accounts.len()).collect::<Vec<_>>() } {
                return Err(plan_err("Saved accounts", "That isn't a valid new order."));
            }
            s.accounts = order.into_iter().map(|i| s.accounts[i].clone()).collect();
            s.save(store);
            Ok(ok("Order saved", &s))
        }
        "/api/accounts/claim" => {
            let name = body.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let password = body.get("password").and_then(Value::as_str).unwrap_or("").to_string();
            if name.is_empty() {
                return Err(plan_err("Claim", "No name given."));
            }
            if password.is_empty() {
                return Err(plan_err("Claim", "Type your account password to confirm the rename - Discord requires it for a username change."));
            }
            let token = lock().token.clone();
            if token.is_empty() {
                return Err(plan_err("Claim", "No active token. Use the account first (Account tab)."));
            }
            let payload = json!({"username": name, "password": password}).to_string();
            let r = agent().patch(ME_URL).header("Authorization", &token).content_type("application/json")
                .config().timeout_global(Some(Duration::from_secs(15))).http_status_as_error(false)
                .build().send(payload.as_str());
            match r {
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    let text = resp.body_mut().with_config().limit(1 << 20).read_to_string().unwrap_or_default();
                    if status == 200 {
                        Ok(json!({"ok": true, "msg": format!("Claimed - your username is now {name}.")}))
                    } else {
                        let msg = serde_json::from_str::<Value>(&text).ok()
                            .and_then(|v| v.get("message").and_then(Value::as_str).map(String::from))
                            .unwrap_or_else(|| format!("HTTP {status}"));
                        Ok(json!({"ok": false, "msg": format!("Couldn't claim it: {msg}")}))
                    }
                }
                Err(e) => Ok(json!({"ok": false, "msg": format!("Connection error: {e}")})),
            }
        }
        "/api/accounts/test_all" => {
            let tokens: Vec<(String, String)> = lock().accounts.iter().map(|a| (a.label.clone(), a.token.clone())).collect();
            let results: Vec<Value> = tokens.iter().map(|(label, tok)| {
                let r = test_token(app, tok);              // updates each account's name / bad flag
                json!({"label": label, "ok": r["ok"].as_bool().unwrap_or(false), "msg": r["msg"]})
            }).collect();
            let bad = results.iter().filter(|r| r["ok"] != true).count();
            let msg = if results.is_empty() { "No saved accounts to test".into() }
                      else { format!("Tested {} - {} ok, {bad} failed", results.len(), results.len() - bad) };
            Ok(json!({"ok": true, "secrets": lock().public(), "results": results, "msg": msg}))
        }
        _ => Err(plan_err("Not ready yet", "This part of Pro Tool isn't in the Rust version yet.")),
    }
}
