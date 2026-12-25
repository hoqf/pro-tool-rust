//! Discord webhooks: found-name messages, test / typed messages, name and picture, the scan summary
//! and the live scoreboard (one message that keeps being edited during a scan).

use crate::names::name_rating;
use crate::scan::{commas, local_now, snapshot};
use crate::secrets::is_snowflake;
use crate::server::{plan_err, App, PlanError, Shared};
use crate::settings::{as_text, truthy};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::time::Duration;

pub const TEMPLATES: &[(&str, &str)] = &[
    ("Default card", r##"{}"##),
    ("Plain text", r##"{"content": "Username `{username}` is available!", "embed": false}"##),
    ("Short card", r##"{"title": "{username}", "desc": "", "footer": "", "timestamp": false}"##),
    ("Loud (@here)", r##"{"content": "@here `{username}` is AVAILABLE", "title": "{username}", "desc": "{length} characters - found at {time}", "color": "#ffcc00"}"##),
];

/// The page's message templates: the default message with each template's changes on top.
pub fn templates() -> Value {
    TEMPLATES.iter().map(|(name, t)| {
        let mut v = json!({"content": "", "embed": true, "timestamp": true, "color": "#ff0000",
                           "title": "Username `{username}` is available", "desc": "Found at {time}. {count} available so far.",
                           "footer": "DSV GUI - based on suenerve/DSV"});
        if let (Some(m), Ok(Value::Object(ch))) = (v.as_object_mut(), serde_json::from_str::<Value>(t)) {
            m.extend(ch);
        }
        json!({"name": name, "values": v})
    }).collect()
}

/// https://discord.com/api/webhooks/<id>/<token> (also ptb./canary., discordapp.com, /api/v10/, ?thread_id=...).
pub fn is_webhook(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let rest = rest.strip_prefix("ptb.").or_else(|| rest.strip_prefix("canary.")).unwrap_or(rest);
    let Some(rest) = rest.strip_prefix("discord.com/api").or_else(|| rest.strip_prefix("discordapp.com/api")) else { return false };
    let rest = match rest.strip_prefix("/v") {
        Some(v) => match v.find(|c: char| !c.is_ascii_digit()) { Some(i) if i > 0 => &v[i..], _ => return false },
        None => rest,
    };
    let Some(rest) = rest.strip_prefix("/webhooks/") else { return false };
    let path = rest.split_once('?').map(|(p, _)| p).unwrap_or(rest);
    let path = path.strip_suffix('/').unwrap_or(path);
    let Some((id, token)) = path.split_once('/') else { return false };
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
        && !token.is_empty() && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Every saved webhook URL (the Webhook tab takes one per line).
pub fn hooks(app: &App) -> Vec<String> {
    app.secrets.lock().unwrap_or_else(|e| e.into_inner()).hook.split_whitespace().map(String::from).collect()
}

/// The Roblox app's own, separate webhook URLs.
pub fn rbx_hooks(app: &App) -> Vec<String> {
    app.secrets.lock().unwrap_or_else(|e| e.into_inner()).rbx_hook.split_whitespace().map(String::from).collect()
}

/// The Minecraft app's own, separate webhook URLs.
pub fn mc_hooks(app: &App) -> Vec<String> {
    app.secrets.lock().unwrap_or_else(|e| e.into_inner()).mc_hook.split_whitespace().map(String::from).collect()
}

/// The TikTok app's own, separate webhook URLs.
pub fn tt_hooks(app: &App) -> Vec<String> {
    app.secrets.lock().unwrap_or_else(|e| e.into_inner()).tt_hook.split_whitespace().map(String::from).collect()
}

/// The Riot app's own, separate webhook URLs.
pub fn rt_hooks(app: &App) -> Vec<String> {
    app.secrets.lock().unwrap_or_else(|e| e.into_inner()).rt_hook.split_whitespace().map(String::from).collect()
}

/// The Xbox app's own, separate webhook URLs.
pub fn xb_hooks(app: &App) -> Vec<String> {
    app.secrets.lock().unwrap_or_else(|e| e.into_inner()).xb_hook.split_whitespace().map(String::from).collect()
}

/// The PSN app's own, separate webhook URLs.
pub fn ps_hooks(app: &App) -> Vec<String> {
    app.secrets.lock().unwrap_or_else(|e| e.into_inner()).ps_hook.split_whitespace().map(String::from).collect()
}

/// The X app's own, separate webhook URLs.
pub fn x_hooks(app: &App) -> Vec<String> {
    app.secrets.lock().unwrap_or_else(|e| e.into_inner()).x_hook.split_whitespace().map(String::from).collect()
}

/// The Discord Vanity app's own, separate webhook URLs.
pub fn dv_hooks(app: &App) -> Vec<String> {
    app.secrets.lock().unwrap_or_else(|e| e.into_inner()).dv_hook.split_whitespace().map(String::from).collect()
}

/// The Roblox Community app's own, separate webhook URLs.
pub fn rc_hooks(app: &App) -> Vec<String> {
    app.secrets.lock().unwrap_or_else(|e| e.into_inner()).rc_hook.split_whitespace().map(String::from).collect()
}

pub fn check_hooks(urls: &[String]) -> Result<(), PlanError> {
    match urls.iter().find(|u| !is_webhook(u)) {
        Some(bad) => Err(plan_err("Webhook", format!("'{}' doesn't look like a Discord webhook URL. Each one should start with https://discord.com/api/webhooks/",
                                                     bad.chars().take(60).collect::<String>()))),
        None => Ok(()),
    }
}

fn need_hooks(app: &App) -> Result<Vec<String>, PlanError> {
    let urls = hooks(app);
    if urls.is_empty() {
        return Err(plan_err("Webhook", "Enter a webhook URL first."));
    }
    check_hooks(&urls)?;
    Ok(urls)
}

/// A request with a JSON body. Returns (HTTP status, body); Err is a connection problem.
pub fn call(method: &str, url: &str, body: &Value, timeout: u64) -> Result<(u16, String), String> {
    let req = if method == "PATCH" { crate::accounts::agent().patch(url) } else { crate::accounts::agent().post(url) };
    let mut r = req.content_type("application/json").config().timeout_global(Some(Duration::from_secs(timeout)))
        .http_status_as_error(false).build().send(body.to_string().as_str()).map_err(|e| e.to_string())?;
    let status = r.status().as_u16();
    Ok((status, r.body_mut().with_config().limit(1 << 20).read_to_string().unwrap_or_default()))
}

/// Post and treat anything but 2xx as a failure (the URL is never put in the message: it holds a secret).
fn post(url: &str, body: &Value) -> Result<(), String> {
    match call("POST", url, body, 15)? {
        (200..=299, _) => Ok(()),
        (code, _) => Err(format!("Discord answered HTTP {code}")),
    }
}

// ------------------------------------------------------------------ the found-name message

#[derive(Clone)]
pub struct HookCfg {
    content: String,
    embed: bool,
    title: String,
    desc: String,
    footer: String,
    timestamp: bool,
    pub color: u32,
}

pub fn hook_cfg(cfg: &Map<String, Value>) -> HookCfg {
    let s = |k: &str| cfg.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let color = u32::from_str_radix(&s("hook_color").trim_start_matches('#').chars().take(6).collect::<String>(), 16).unwrap_or(0xFF0000);
    let b = |k: &str| cfg.get(k).map(truthy).unwrap_or(false);
    HookCfg { content: s("hook_content"), embed: b("hook_embed"), title: s("hook_title"), desc: s("hook_desc"),
              footer: s("hook_footer"), timestamp: b("hook_ts"), color }
}

/// {placeholders} for a found name. `available` / `checked` are the counts before this name.
pub fn hook_ctx(name: &str, available: u64, checked: u64) -> Vec<(&'static str, String)> {
    let [y, mo, d, h, mi, s] = local_now();
    vec![("username", name.into()), ("length", name.len().to_string()), ("time", format!("{h:02}:{mi:02}:{s:02}")),
         ("date", format!("{y}-{mo:02}-{d:02}")), ("count", (available + 1).to_string()), ("checked", (checked + 1).to_string())]
}

/// Fill {placeholders}; unknown braces are left alone. A typed "\n" is a new line.
fn render(tpl: &str, ctx: &[(&str, String)]) -> String {
    ctx.iter().fold(tpl.replace("\\n", "\n"), |out, (k, v)| out.replace(&format!("{{{k}}}"), v))
}

fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// The message settings as the JSON Discord expects (within Discord's size limits).
pub fn payload(c: &HookCfg, ctx: &[(&str, String)]) -> Value {
    let mut p = Map::new();
    let content = render(&c.content, ctx).trim().to_string();
    if !content.is_empty() {
        p.insert("content".into(), json!(cut(&content, 2000)));
    }
    if c.embed {
        let mut e = Map::new();
        e.insert("color".into(), json!(c.color & 0xFFFFFF));
        let (title, desc, footer) = (render(&c.title, ctx), render(&c.desc, ctx), render(&c.footer, ctx));
        if !title.trim().is_empty() { e.insert("title".into(), json!(cut(title.trim(), 256))); }
        if !desc.trim().is_empty() { e.insert("description".into(), json!(cut(desc.trim(), 4096))); }
        if !footer.trim().is_empty() { e.insert("footer".into(), json!({"text": cut(footer.trim(), 2048)})); }
        let has_text = e.len() > 1;
        if c.timestamp { e.insert("timestamp".into(), json!(utc_iso())); }
        if has_text {
            p.insert("embeds".into(), json!([e]));
        }
    }
    if p.is_empty() {                       // Discord rejects empty messages
        let name = ctx.iter().find(|(k, _)| *k == "username").map(|(_, v)| v.as_str()).unwrap_or("");
        p.insert("content".into(), json!(format!("Username `{name}` is available")));
    }
    Value::Object(p)
}

/// The current time in UTC, ISO 8601 (for embed timestamps).
pub fn utc_iso() -> String {
    let secs = crate::scan::now_secs() as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // civil date from days since 1970-01-01 (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}+00:00", rem / 3600, rem / 60 % 60, rem % 60)
}

pub fn fmt_duration(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m {}s", s / 60, s % 60),
        3600..=86399 => format!("{}h {}m", s / 3600, s % 3600 / 60),
        _ => format!("{}d {}h", s / 86400, s % 86400 / 3600),
    }
}

/// Post one message to every webhook in `urls` and say which ones failed.
pub(crate) fn send_to(urls: &[String], body: &Value, what: &str) -> Value {
    let failed: Vec<String> = urls.iter().enumerate()
        .filter_map(|(n, u)| post(u, body).err().map(|e| format!("#{}: {e}", n + 1))).collect();
    if failed.is_empty() {
        let msg = if urls.len() == 1 { format!("{what} sent.") } else { format!("{what} sent to all {} webhooks.", urls.len()) };
        return json!({"ok": true, "msg": msg});
    }
    json!({"ok": false, "msg": cut(&format!("{what} failed for {} of {} webhook(s) - {}", failed.len(), urls.len(), failed.join("; ")), 400)})
}

/// The found-name message, sent while scanning. Failures go to the log.
pub fn announce(app: &App, urls: &[String], c: &HookCfg, name: &str, available: u64, checked: u64) {
    let body = payload(c, &hook_ctx(name, available, checked));
    for u in urls {
        if let Err(e) = post(u, &body) {
            app.scan.add_log(&format!("Webhook failed: {e}"), "err");
        }
    }
}

/// "Scan finished" card at the end of a scan.
pub fn summary(app: &App, urls: &[String], color: u32, reason: &str, n: [u64; 4], secs: f64, found: &[String]) {
    let [checked, available, taken, errors] = n;
    let mut desc = format!("{reason}. {} checked, {available} available, {taken} taken, {errors} errors in {}.", commas(checked), fmt_duration(secs));
    if !found.is_empty() {
        desc += &format!("\nAvailable: {}{}", found.iter().take(20).cloned().collect::<Vec<_>>().join(", "), if found.len() > 20 { " ..." } else { "" });
    }
    let body = json!({"embeds": [{"title": "Scan finished", "description": cut(&desc, 4000), "color": color & 0xFFFFFF, "timestamp": utc_iso()}]});
    for u in urls {
        if let Err(e) = post(u, &body) {
            app.scan.add_log(&format!("Summary webhook failed: {e}"), "err");
        }
    }
}

// ------------------------------------------------------------------ webhook cards

/// A webhook's name, picture and channel, from Discord (a webhook URL can read itself, no token needed).
fn hook_info(url: &str) -> Value {
    let base = url.split('?').next().unwrap_or(url);
    match crate::accounts::get(base, None, 8) {
        Ok((200, body)) => {
            let d: Value = serde_json::from_str(&body).unwrap_or_default();
            let t = |k: &str| d.get(k).map(as_text).unwrap_or_default();
            let mut a = crate::secrets::Account::default();
            a.set_profile(&t("id"), &t("avatar"), "", 0);
            let ch = t("channel_id");
            json!({"ok": true, "uid": a.uid, "avatar": a.avatar, "name": cut(&t("name"), 80),
                   "channel": if is_snowflake(&ch) { ch } else { String::new() }})
        }
        Ok((code, _)) => json!({"ok": false, "why": if code == 404 { "deleted".to_string() } else { format!("HTTP {code}") }}),
        Err(_) => json!({"ok": false, "why": "couldn't reach Discord"}),
    }
}

fn sniff_image(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") { return Some("image/png"); }
    if data.starts_with(b"\xff\xd8") { return Some("image/jpeg"); }
    if data.starts_with(b"GIF8") { return Some("image/gif"); }
    if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" { return Some("image/webp"); }
    None
}

/// The /api/webhook* requests. None = not one of these paths.
pub fn handle(path: &str, body: &Map<String, Value>, app: &Shared) -> Option<Result<Value, PlanError>> {
    if path != "/api/webhook" && !path.starts_with("/api/webhook/") {
        return None;
    }
    let text = |k: &str| body.get(k).map(as_text).unwrap_or_default();
    Some((|| match path {
        "/api/webhook" => {
            let mut urls: Vec<String> = vec![];
            for u in text("url").split_whitespace() {
                if !urls.iter().any(|x| x == u) && urls.len() < 10 {   // one per line, no repeats
                    urls.push(u.into());
                }
            }
            check_hooks(&urls)?;
            let mut s = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
            s.hook = urls.join("\n");
            s.save(&app.store);
            Ok(json!({"ok": true}))
        }
        "/api/webhook/test" => {
            let urls = need_hooks(app)?;
            Ok(send_to(&urls, &payload(&hook_cfg(&app.store.merged()), &hook_ctx("example", 0, 0)), "Test message"))
        }
        "/api/webhook/send" => {                        // a message you type yourself, from the Webhook tab
            let msg = text("text").trim().to_string();
            if msg.is_empty() {
                return Err(plan_err("Webhook", "Type a message first."));
            }
            let mut urls = need_hooks(app)?;
            if let Some(i) = body.get("i").and_then(Value::as_i64) {
                if i < 0 || i as usize >= urls.len() {
                    return Err(plan_err("Webhook", "That webhook isn't saved any more."));
                }
                urls = vec![urls[i as usize].clone()];
            }
            Ok(send_to(&urls, &json!({"content": cut(&msg, 2000)}), "Message"))
        }
        "/api/webhook/info" => Ok(json!({"ok": true, "hooks": hooks(app).iter().map(|u| hook_info(u)).collect::<Vec<_>>()})),
        "/api/webhook/load" => {
            let urls = need_hooks(app)?;
            let base = urls[0].split('?').next().unwrap_or("");
            Ok(match crate::accounts::get(base, None, 15) {
                Ok((200, b)) => {
                    let name = serde_json::from_str::<Value>(&b).ok().and_then(|v| v["name"].as_str().map(String::from)).unwrap_or_default();
                    json!({"ok": true, "name": name, "msg": "Loaded the webhook's current name."})
                }
                Ok((code, _)) => json!({"ok": false, "msg": format!("Couldn't load it (HTTP {code}).")}),
                Err(e) => json!({"ok": false, "msg": format!("Couldn't load it: {e}")}),
            })
        }
        "/api/webhook/identity" => {
            let urls = need_hooks(app)?;
            let mut rb = Map::new();
            let name = text("name").trim().to_string();
            if !name.is_empty() {
                rb.insert("name".into(), json!(cut(&name, 80)));
            }
            if body.get("remove_avatar").map(truthy).unwrap_or(false) {
                rb.insert("avatar".into(), Value::Null);
            } else if body.get("avatar").map(truthy).unwrap_or(false) {
                let raw = text("avatar");
                let data = B64.decode(raw.rsplit(',').next().unwrap_or("").trim())
                    .map_err(|_| plan_err("Webhook", "Couldn't read that picture."))?;
                if data.len() > 8 * 1024 * 1024 {
                    return Err(plan_err("Webhook", "That picture is larger than 8 MB."));
                }
                let mime = sniff_image(&data).ok_or_else(|| plan_err("Webhook", "Unsupported picture type (use PNG, JPG, GIF or WEBP)."))?;
                rb.insert("avatar".into(), json!(format!("data:{mime};base64,{}", B64.encode(&data))));
            }
            if rb.is_empty() {
                return Err(plan_err("Webhook", "Type a name and/or choose a picture first."));
            }
            let rb = Value::Object(rb);
            let failed: Vec<String> = urls.iter().enumerate().filter_map(|(n, u)| {
                match call("PATCH", u.split('?').next().unwrap_or(""), &rb, 30) {
                    Ok((200, _)) => None,
                    Ok((code, b)) => {
                        let why = serde_json::from_str::<Value>(&b).ok().and_then(|v| v["message"].as_str().map(String::from)).unwrap_or_default();
                        Some(format!("#{}: Discord refused it (HTTP {code}) {why}", n + 1).trim().to_string())
                    }
                    Err(e) => Some(format!("#{}: {e}", n + 1)),
                }
            }).collect();
            Ok(if failed.is_empty() {
                json!({"ok": true, "msg": if urls.len() == 1 { "Webhook updated.".to_string() } else { format!("All {} webhooks updated.", urls.len()) }})
            } else {
                json!({"ok": false, "msg": cut(&failed.join("; "), 300)})
            })
        }
        _ => Err(plan_err("Not found", "Unknown webhook request.")),
    })())
}

// ------------------------------------------------------------------ live scoreboard

/// One Discord embed with how the scan is going.
fn scoreboard(st: &Value) -> Value {
    let (running, paused) = (st["running"] == true, st["paused"] == true);
    let stat = |k: &str| st["stats"][k].as_u64().unwrap_or(0);
    let (checked, total) = (stat("checked"), st["total"].as_f64().unwrap_or(0.0));
    let (colour, head) = if running && paused { (0xE0B400, "⏸️ Paused".to_string()) }
                         else if running { (0x3BA55C, "🟢 Scanning".to_string()) }
                         else { (0x4F545C, format!("⚪ {}", st["status"].as_str().filter(|s| !s.is_empty()).unwrap_or("Finished"))) };
    let mut lines = vec![format!("**{head}**")];
    if total > 0.0 {
        let frac = (checked as f64 / total).clamp(0.0, 1.0);
        let filled = (frac * 18.0).round() as usize;
        let total_txt = if total < 9e15 { commas(total as u64) } else { format!("{total:.3e}") };
        lines.push(format!("`{}{}` {:.1}%  ·  {} / {total_txt}", "▰".repeat(filled), "▱".repeat(18 - filled), frac * 100.0, commas(checked)));
    }
    let mut extra = vec![];
    let f = |k: &str| st[k].as_f64().unwrap_or(0.0);
    if f("elapsed") > 0.0 { extra.push(format!("⏱️ {}", fmt_duration(f("elapsed")))); }
    if running && f("eta") > 0.0 { extra.push(format!("ETA ~{}", fmt_duration(f("eta")))); }
    if running && f("pace") > 0.0 { extra.push(format!("{:.2} s/check", f("pace"))); }
    if let Some(a) = st["account"].as_str().filter(|a| !a.is_empty()) { extra.push(format!("👤 {a}")); }
    if !extra.is_empty() { lines.push(extra.join("  ·  ")); }
    let mut fields: Vec<Value> = [("Checked", "checked"), ("Available", "available"), ("Taken", "taken"), ("Errors", "errors")]
        .iter().map(|(k, v)| json!({"name": k, "value": commas(stat(v)), "inline": true})).collect();
    let found: Vec<&str> = st["found"].as_array().map(|a| a.iter().rev().take(8).filter_map(Value::as_str).collect()).unwrap_or_default();
    if !found.is_empty() {
        let v = found.iter().map(|n| format!("`{n}` · **{}**/10", name_rating(n))).collect::<Vec<_>>().join("\n");
        fields.push(json!({"name": "Latest available", "inline": false, "value": cut(&v, 1024)}));
    }
    let now_ms = crate::scan::now_secs() * 1000.0;
    let alerts: Vec<&Value> = st["token_alerts"].as_array().map(|a| a.iter()
        .filter(|x| now_ms - x["id"].as_f64().unwrap_or(0.0) < 30.0 * 60.0 * 1000.0).collect()).unwrap_or_default();
    if !alerts.is_empty() {
        let v = alerts[alerts.len().saturating_sub(3)..].iter()
            .map(|a| format!("{} (…{}): {}", as_text(&a["label"]), as_text(&a["tail"]), as_text(&a["why"]))).collect::<Vec<_>>().join("\n");
        fields.push(json!({"name": "⚠️ Token not working", "inline": false, "value": cut(&v, 1024)}));
    }
    let ver = crate::server::APP_VERSION;
    json!({"title": "Pro Tool - live scoreboard", "description": lines.join("\n"), "color": colour, "fields": fields,
           "footer": {"text": format!("Pro Tool{} · updates every few seconds", if ver.is_empty() { String::new() } else { format!(" v{ver}") })},
           "timestamp": utc_iso()})
}

/// Posts one scoreboard message when a scan starts and keeps editing it until the scan ends
/// (a webhook may edit its own messages, so no bot is needed). Runs for the life of the app.
pub fn live_board(app: Shared) {
    let (mut msgs, mut was_running, mut warned) = (HashMap::<String, String>::new(), false, false);
    loop {
        std::thread::sleep(Duration::from_secs(5));
        let (cfg, urls, running) = (app.store.merged(), hooks(&app), app.scan.running());
        if !(truthy(&cfg["hook_live"]) && !urls.is_empty()) || truthy(&cfg["test_mode"]) {
            msgs.clear();
            was_running = running;
            continue;
        }
        if running && !was_running {
            msgs.clear();                        // a new scan gets new messages
        }
        if !running && !was_running {
            continue;                            // nothing to show between scans
        }
        let embed = scoreboard(&snapshot(&app, u64::MAX));
        for hook in &urls {
            let (base, query) = hook.split_once('?').unwrap_or((hook, ""));
            let base = base.trim_end_matches('/');
            let res = match msgs.get(hook) {
                Some(id) => {
                    let url = format!("{base}/messages/{id}{}", if query.is_empty() { String::new() } else { format!("?{query}") });
                    let r = call("PATCH", &url, &json!({"embeds": [embed]}), 15);
                    if matches!(r, Ok((404, _))) {
                        msgs.remove(hook);           // someone deleted the message: post a new one next time
                    }
                    r
                }
                None => {
                    let name = cfg["hook_name"].as_str().filter(|n| !n.is_empty()).unwrap_or("Pro Tool");
                    let url = format!("{base}?wait=true{}", if query.is_empty() { String::new() } else { format!("&{query}") });
                    let r = call("POST", &url, &json!({"embeds": [embed], "username": cut(name, 80)}), 15);
                    if let Ok((200..=299, b)) = &r {
                        if let Some(id) = serde_json::from_str::<Value>(b).ok().and_then(|v| v["id"].as_str().map(String::from)) {
                            msgs.insert(hook.clone(), id);
                            app.scan.add_log("Live scoreboard posted to your webhook's channel.", "info");
                        }
                    }
                    r
                }
            };
            match res {
                Ok((429, b)) => {
                    let wait = serde_json::from_str::<Value>(&b).ok().and_then(|v| v["retry_after"].as_f64()).unwrap_or(5.0);
                    std::thread::sleep(Duration::from_secs_f64(wait.clamp(0.0, 30.0)));
                }
                Ok((200..=299, _)) => warned = false,
                Ok((404, _)) => {}
                Ok((code, _)) if !warned => {
                    warned = true;
                    app.scan.add_log(&format!("Live scoreboard: Discord answered HTTP {code} - check the webhook URL."), "err");
                }
                _ => {}
            }
        }
        was_running = running;                   // the scan just ended: that was its final update
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhook_urls() {
        for ok in ["https://discord.com/api/webhooks/123/abc-DEF_9", "https://ptb.discord.com/api/v10/webhooks/1/x/",
                   "https://discordapp.com/api/webhooks/1/x?thread_id=5"] {
            assert!(is_webhook(ok), "{ok}");
        }
        for bad in ["http://discord.com/api/webhooks/1/x", "https://discord.com.evil.io/api/webhooks/1/x",
                    "https://discord.com/api/webhooks/x/y", "https://discord.com/api/webhooks/1/", "https://discord.com/api/v/webhooks/1/x"] {
            assert!(!is_webhook(bad), "{bad}");
        }
    }

    #[test]
    fn message_payload() {
        let mut c = HookCfg { content: "".into(), embed: true, title: "`{username}`".into(), desc: "{length} chars\\nnext".into(),
                              footer: "".into(), timestamp: false, color: 0x12345678 };
        let p = payload(&c, &hook_ctx("abcd", 0, 0));
        assert_eq!(p, json!({"embeds": [{"color": 0x345678, "title": "`abcd`", "description": "4 chars\nnext"}]}));
        (c.embed, c.content) = (false, "  ".into());
        assert_eq!(payload(&c, &hook_ctx("ab", 0, 0)), json!({"content": "Username `ab` is available"}));
    }

    #[test]
    fn same_messages_as_python() {
        let ctx: Vec<(&str, String)> = [("username", "abcd"), ("length", "4"), ("time", "12:00:00"), ("date", "2026-12-12"),
                                        ("count", "3"), ("checked", "9")].iter().map(|(k, v)| (*k, v.to_string())).collect();
        let cfg = |ch: Value| { let mut m = crate::settings::defaults(); m.insert("hook_ts".into(), json!(false)); m.extend(ch.as_object().cloned().unwrap()); hook_cfg(&m) };
        // expected: core.build_webhook_payload(hook_cfg(...)) from the Python version, same settings and ctx
        let card = json!({"color": 16711680, "title": "Username `abcd` is available", "description": "Found at 12:00:00. 3 available so far.", "footer": {"text": "DSV GUI - based on suenerve/DSV"}});
        assert_eq!(payload(&cfg(json!({})), &ctx), json!({"embeds": [card]}));
        let mut loud = card.clone();
        loud["color"] = json!(16763904);
        assert_eq!(payload(&cfg(json!({"hook_content": "@here `{username}` {count}/{checked} {date}\\n{nope}", "hook_color": "#ffcc00"})), &ctx),
                   json!({"content": "@here `abcd` 3/9 2026-12-12\n{nope}", "embeds": [loud]}));
        let plain = json!({"content": "Username `abcd` is available"});
        assert_eq!(payload(&cfg(json!({"hook_embed": false, "hook_content": ""})), &ctx), plain);
        assert_eq!(payload(&cfg(json!({"hook_title": "", "hook_desc": "", "hook_footer": "  ", "hook_color": "zzz"})), &ctx), plain);
        let names: Vec<Value> = templates().as_array().unwrap().iter().map(|t| t["name"].clone()).collect();
        assert_eq!(names, ["Default card", "Plain text", "Short card", "Loud (@here)"]);
    }

    #[test]
    fn utc_dates() {
        assert!(utc_iso().len() == 25 && utc_iso().starts_with("20"));
        assert_eq!(fmt_duration(3725.0), "1h 2m");
    }
}
