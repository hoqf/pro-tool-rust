//! The local web server the page talks to (127.0.0.1 only).

use crate::secrets::Secrets;
use crate::settings::Store;
use serde_json::{json, Map, Value};
use std::io::Read;
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Method, Request, Response, Server};

pub const CREDIT: &str = "Based on DSV by suenerve (github.com/suenerve/DSV) - non-commercial use";
pub const APP_VERSION: &str = "";   // the version name people see ("" = none)
pub const APP_BUILD: u64 = 54;       // hidden update number; only this decides "update available"

const CHANGELOG: &str = include_str!("../CHANGELOG.md");

const LOCAL_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];
const MAX_BODY: usize = 40 * 1024 * 1024;

/// Everything the request handlers share.
pub struct App {
    pub store: Store,
    pub secrets: Mutex<Secrets>,
    pub scan: crate::scan::Scan,
    pub roblox: crate::roblox::Roblox,
    pub minecraft: crate::minecraft::Minecraft,
    pub tiktok: crate::tiktok::TikTok,
    pub riot: crate::riot::Riot,
    pub xbox: crate::xbox::Xbox,
    pub psn: crate::psn::Psn,
    pub x: crate::x::X,
    pub dv: crate::discord_vanity::DiscordVanity,
    pub chess: crate::chess::Chess,
}

pub type Shared = Arc<App>;

/// A request the page sent that can't be done, said in plain words (shown as a toast).
pub struct PlanError {
    pub title: String,
    pub msg: String,
}

pub fn plan_err(title: &str, msg: impl Into<String>) -> PlanError {
    PlanError { title: title.into(), msg: msg.into() }
}

// ------------------------------------------------------------------ embedded page

struct Asset {
    path: &'static str,
    body: &'static [u8],
    mime: &'static str,
}

const ASSETS: &[Asset] = &[
    Asset { path: "index.html", body: include_bytes!("../web/index.html"), mime: "text/html; charset=utf-8" },
    Asset { path: "models/logo.glb", body: include_bytes!("../web/models/logo.glb"), mime: "model/gltf-binary" },
    Asset { path: "manifest.webmanifest", body: include_bytes!("../web/manifest.webmanifest"), mime: "application/manifest+json" },
    Asset { path: "icons/app.ico", body: include_bytes!("../web/icons/app.ico"), mime: "image/x-icon" },
    Asset { path: "icons/icon-32.png", body: include_bytes!("../web/icons/icon-32.png"), mime: "image/png" },
    Asset { path: "icons/icon-180.png", body: include_bytes!("../web/icons/icon-180.png"), mime: "image/png" },
    Asset { path: "icons/icon-192.png", body: include_bytes!("../web/icons/icon-192.png"), mime: "image/png" },
    Asset { path: "icons/icon-512.png", body: include_bytes!("../web/icons/icon-512.png"), mime: "image/png" },
    Asset { path: "assets/bg.jpg", body: include_bytes!("../web/assets/bg.jpg"), mime: "image/jpeg" },
];

// ------------------------------------------------------------------ serving

pub fn serve(server: Server, app: Shared) {
    for req in server.incoming_requests() {
        let app = app.clone();
        std::thread::spawn(move || handle(req, &app));
    }
}

fn header(k: &str, v: &str) -> Header {
    Header::from_bytes(k.as_bytes(), v.as_bytes()).expect("valid header")
}

fn respond(req: Request, code: u16, body: Vec<u8>, ctype: &str, extra: &[(&str, &str)]) {
    let mut r = Response::from_data(body).with_status_code(code).with_header(header("Content-Type", ctype));
    for (k, v) in [("Cache-Control", "no-store"), ("X-Content-Type-Options", "nosniff"),
                   ("X-Frame-Options", "DENY"), ("Referrer-Policy", "no-referrer")].iter().chain(extra) {
        r.add_header(header(k, v));
    }
    let _ = req.respond(r);
}

fn respond_json(req: Request, code: u16, v: &Value) {
    respond(req, code, v.to_string().into_bytes(), "application/json; charset=utf-8", &[]);
}

fn get_header<'a>(req: &'a Request, name: &'static str) -> &'a str {
    req.headers().iter().find(|h| h.field.equiv(name)).map(|h| h.value.as_str()).unwrap_or("")
}

fn handle(mut req: Request, app: &Shared) {
    // local only: refuse other Host names (blocks DNS-rebinding pages)
    let host = get_header(&req, "Host").to_ascii_lowercase();
    let host = host.rsplit_once(':').map(|(h, p)| if p.bytes().all(|b| b.is_ascii_digit()) { h } else { host.as_str() })
        .unwrap_or(&host).to_string();
    if !LOCAL_HOSTS.contains(&host.as_str()) {
        return respond(req, 403, b"Forbidden".to_vec(), "text/plain; charset=utf-8", &[]);
    }
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let (path, query) = (path.to_string(), query.to_string());

    if *req.method() == Method::Get {
        return match path.as_str() {
            "/api/config" => respond_json(req, 200, &config(app)),
            "/api/state" => {
                let since = query.split('&').find_map(|kv| kv.strip_prefix("since=")).and_then(|v| v.parse().ok()).unwrap_or(0);
                respond_json(req, 200, &crate::scan::snapshot(app, since))
            }
            "/api/results" => results(req, app, &query),
            "/api/graveyard" => graveyard(req, app),
            "/api/changelog" => respond(req, 200, CHANGELOG.as_bytes().to_vec(), "text/plain; charset=utf-8", &[]),
            "/api/roblox/config" => respond_json(req, 200, &roblox_config(app)),
            "/api/roblox/state" => {
                let since = query.split('&').find_map(|kv| kv.strip_prefix("since=")).and_then(|v| v.parse().ok()).unwrap_or(0);
                respond_json(req, 200, &crate::roblox::snapshot(app, since))
            }
            "/api/roblox/results" => roblox_results(req, app, &query),
            "/api/minecraft/config" => respond_json(req, 200, &minecraft_config(app)),
            "/api/minecraft/state" => {
                let since = query.split('&').find_map(|kv| kv.strip_prefix("since=")).and_then(|v| v.parse().ok()).unwrap_or(0);
                respond_json(req, 200, &crate::minecraft::snapshot(app, since))
            }
            "/api/minecraft/results" => minecraft_results(req, app, &query),
            "/api/tiktok/config" => respond_json(req, 200, &tiktok_config(app)),
            "/api/tiktok/state" => {
                let since = query.split('&').find_map(|kv| kv.strip_prefix("since=")).and_then(|v| v.parse().ok()).unwrap_or(0);
                respond_json(req, 200, &crate::tiktok::snapshot(app, since))
            }
            "/api/tiktok/results" => tiktok_results(req, app, &query),
            "/api/riot/config" => respond_json(req, 200, &riot_config(app)),
            "/api/riot/state" => {
                let since = query.split('&').find_map(|kv| kv.strip_prefix("since=")).and_then(|v| v.parse().ok()).unwrap_or(0);
                respond_json(req, 200, &crate::riot::snapshot(app, since))
            }
            "/api/riot/results" => riot_results(req, app, &query),
            "/api/xbox/config" => respond_json(req, 200, &xbox_config(app)),
            "/api/xbox/state" => {
                let since = query.split('&').find_map(|kv| kv.strip_prefix("since=")).and_then(|v| v.parse().ok()).unwrap_or(0);
                respond_json(req, 200, &crate::xbox::snapshot(app, since))
            }
            "/api/xbox/results" => xbox_results(req, app, &query),
            "/api/psn/config" => respond_json(req, 200, &psn_config(app)),
            "/api/psn/state" => {
                let since = query.split('&').find_map(|kv| kv.strip_prefix("since=")).and_then(|v| v.parse().ok()).unwrap_or(0);
                respond_json(req, 200, &crate::psn::snapshot(app, since))
            }
            "/api/psn/results" => psn_results(req, app, &query),
            "/api/x/config" => respond_json(req, 200, &x_config(app)),
            "/api/x/state" => {
                let since = query.split('&').find_map(|kv| kv.strip_prefix("since=")).and_then(|v| v.parse().ok()).unwrap_or(0);
                respond_json(req, 200, &crate::x::snapshot(app, since))
            }
            "/api/x/results" => x_results(req, app, &query),
            "/api/dv/config" => respond_json(req, 200, &dv_config(app)),
            "/api/dv/state" => {
                let since = query.split('&').find_map(|kv| kv.strip_prefix("since=")).and_then(|v| v.parse().ok()).unwrap_or(0);
                respond_json(req, 200, &crate::discord_vanity::snapshot(app, since))
            }
            "/api/dv/results" => dv_results(req, app, &query),
            "/api/gen/config" => respond_json(req, 200, &json!({"settings": crate::generator::settings(app)})),
            "/api/chess/config" => respond_json(req, 200, &chess_config(app)),
            "/api/chess/state" => {
                let since = query.split('&').find_map(|kv| kv.strip_prefix("since=")).and_then(|v| v.parse().ok()).unwrap_or(0);
                respond_json(req, 200, &crate::chess::snapshot(app, since))
            }
            "/api/chess/results" => chess_results(req, app, &query),
            _ => static_file(req, &path),
        };
    }
    if *req.method() != Method::Post {
        return respond_json(req, 405, &json!({"ok": false, "error": "Method not allowed"}));
    }
    // JSON only: browsers can't send this cross-site without a CORS preflight we never answer
    if !get_header(&req, "Content-Type").starts_with("application/json") {
        return respond_json(req, 415, &json!({"ok": false, "error": "JSON only"}));
    }
    let len: usize = get_header(&req, "Content-Length").parse().unwrap_or(0);
    if len > MAX_BODY {
        return respond_json(req, 413, &json!({"ok": false, "error": "Too large"}));
    }
    let mut raw = Vec::new();
    if req.as_reader().take(MAX_BODY as u64 + 1).read_to_end(&mut raw).is_err() || raw.len() > MAX_BODY {
        return respond_json(req, 400, &json!({"ok": false, "error": "Bad request"}));
    }
    let body = match serde_json::from_slice::<Value>(if raw.is_empty() { b"{}" } else { &raw }) {
        Ok(Value::Object(m)) => m,
        Ok(_) => Map::new(),
        Err(_) => return respond_json(req, 400, &json!({"ok": false, "error": "Bad JSON"})),
    };
    match post(&path, &body, app) {
        Some(Ok(v)) => respond_json(req, 200, &v),
        Some(Err(e)) => respond_json(req, 200, &json!({"ok": false, "title": e.title, "error": e.msg})),
        None => respond_json(req, 404, &json!({"ok": false, "error": "not found"})),
    }
}

fn static_file(req: Request, path: &str) {
    let rel = if path == "/" || path.is_empty() { "index.html" } else { path.trim_start_matches('/') };
    match ASSETS.iter().find(|a| a.path == rel) {
        Some(a) => respond(req, 200, a.body.to_vec(), a.mime, &[]),
        None => respond_json(req, 404, &json!({"error": "not found"})),
    }
}

// ------------------------------------------------------------------ GET handlers

fn config(app: &App) -> Value {
    let cfg = app.store.merged();
    let mut settings = cfg.clone();
    settings.remove("presets");
    let mut presets: Vec<String> = cfg["presets"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
    presets.sort();
    let favourites: Vec<Value> = app.store.load().get("favourites").and_then(Value::as_array)
        .map(|a| a.iter().filter(|v| v.is_string()).cloned().collect()).unwrap_or_default();
    let p = &app.store.paths;
    json!({
        "version": APP_VERSION,
        "can_update": crate::update::CAN_UPDATE,
        "settings": settings,
        "presets": presets,
        "secrets": app.secrets.lock().unwrap_or_else(|e| e.into_inner()).public(),
        "languages": app.scan.languages(&app.store),
        "dict_label": app.scan.dict_label(&cfg),
        "dict_msg": app.scan.dict_msg.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        "history": count_lines(&p.checked),
        "results_file": crate::scan::results_file(&app.store, &cfg).to_string_lossy(),
        "data_dir": p.dir.to_string_lossy(),
        "is_windows": cfg!(windows),
        "credit": CREDIT,
        "favourites": favourites,
        "signup_url": "https://discord.com/register",
        "templates": crate::webhook::templates(),
    })
}

fn results(req: Request, app: &App, query: &str) {
    let file = &crate::scan::results_file(&app.store, &app.store.merged());
    let names: Vec<String> = std::fs::read_to_string(file).unwrap_or_default()
        .lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
    if query.split('&').any(|kv| kv.starts_with("download=")) {
        let mut text = names.join("\n");
        text.push('\n');
        return respond(req, 200, text.into_bytes(), "text/plain; charset=utf-8",
                       &[("Content-Disposition", "attachment; filename=\"available_usernames.txt\"")]);
    }
    respond_json(req, 200, &json!({"names": names, "file": file.to_string_lossy()}))
}

fn graveyard(req: Request, app: &App) {
    let entries: Vec<Value> = std::fs::read_to_string(&app.store.paths.graveyard).unwrap_or_default()
        .lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).collect();
    respond_json(req, 200, &json!({"entries": entries}));
}

fn roblox_config(app: &App) -> Value {
    json!({"settings": crate::roblox::settings(app), "signup_url": "https://www.roblox.com/signup"})
}

fn roblox_results(req: Request, app: &App, query: &str) {
    let names = crate::roblox::results(app);
    if query.split('&').any(|kv| kv.starts_with("download=")) {
        let mut text = names.join("\n");
        text.push('\n');
        return respond(req, 200, text.into_bytes(), "text/plain; charset=utf-8",
                       &[("Content-Disposition", "attachment; filename=\"roblox_usernames.txt\"")]);
    }
    respond_json(req, 200, &json!({"names": names}));
}

fn minecraft_config(app: &App) -> Value {
    json!({"settings": crate::minecraft::settings(app), "signup_url": "https://www.minecraft.net/en-us/store/minecraft-java-bedrock-edition-pc"})
}

fn minecraft_results(req: Request, app: &App, query: &str) {
    let names = crate::minecraft::results(app);
    if query.split('&').any(|kv| kv.starts_with("download=")) {
        let mut text = names.join("\n");
        text.push('\n');
        return respond(req, 200, text.into_bytes(), "text/plain; charset=utf-8",
                       &[("Content-Disposition", "attachment; filename=\"minecraft_usernames.txt\"")]);
    }
    respond_json(req, 200, &json!({"names": names}));
}

fn tiktok_config(app: &App) -> Value {
    json!({"settings": crate::tiktok::settings(app), "signup_url": "https://www.tiktok.com/signup", "unofficial": true})
}

fn tiktok_results(req: Request, app: &App, query: &str) {
    let names = crate::tiktok::results(app);
    if query.split('&').any(|kv| kv.starts_with("download=")) {
        let mut text = names.join("\n");
        text.push('\n');
        return respond(req, 200, text.into_bytes(), "text/plain; charset=utf-8",
                       &[("Content-Disposition", "attachment; filename=\"tiktok_usernames.txt\"")]);
    }
    respond_json(req, 200, &json!({"names": names}));
}

fn riot_config(app: &App) -> Value {
    let key = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
    json!({"settings": crate::riot::settings(app), "signup_url": "https://www.riotgames.com/en/signup",
           "key_set": !key.riot_key.is_empty(), "key_tail": crate::secrets::tail(&key.riot_key)})
}

fn riot_results(req: Request, app: &App, query: &str) {
    let names = crate::riot::results(app);
    if query.split('&').any(|kv| kv.starts_with("download=")) {
        let mut text = names.join("\n");
        text.push('\n');
        return respond(req, 200, text.into_bytes(), "text/plain; charset=utf-8",
                       &[("Content-Disposition", "attachment; filename=\"riot_ids.txt\"")]);
    }
    respond_json(req, 200, &json!({"names": names}));
}

fn xbox_config(app: &App) -> Value {
    json!({"settings": crate::xbox::settings(app), "account": crate::xbox::account(app)})
}

fn xbox_results(req: Request, app: &App, query: &str) {
    let names = crate::xbox::results(app);
    if query.split('&').any(|kv| kv.starts_with("download=")) {
        let mut text = names.join("\n");
        text.push('\n');
        return respond(req, 200, text.into_bytes(), "text/plain; charset=utf-8",
                       &[("Content-Disposition", "attachment; filename=\"xbox_gamertags.txt\"")]);
    }
    respond_json(req, 200, &json!({"names": names}));
}

fn psn_config(app: &App) -> Value {
    json!({"settings": crate::psn::settings(app)})
}

fn psn_results(req: Request, app: &App, query: &str) {
    let names = crate::psn::results(app);
    if query.split('&').any(|kv| kv.starts_with("download=")) {
        let mut text = names.join("\n");
        text.push('\n');
        return respond(req, 200, text.into_bytes(), "text/plain; charset=utf-8",
                       &[("Content-Disposition", "attachment; filename=\"psn_online_ids.txt\"")]);
    }
    respond_json(req, 200, &json!({"names": names}));
}

fn x_config(app: &App) -> Value {
    json!({"settings": crate::x::settings(app), "signup_url": "https://x.com/i/flow/signup", "unofficial": true})
}

fn x_results(req: Request, app: &App, query: &str) {
    let names = crate::x::results(app);
    if query.split('&').any(|kv| kv.starts_with("download=")) {
        let mut text = names.join("\n");
        text.push('\n');
        return respond(req, 200, text.into_bytes(), "text/plain; charset=utf-8",
                       &[("Content-Disposition", "attachment; filename=\"x_usernames.txt\"")]);
    }
    respond_json(req, 200, &json!({"names": names}));
}

fn dv_config(app: &App) -> Value {
    json!({"settings": crate::discord_vanity::settings(app), "unofficial": true})
}

fn dv_results(req: Request, app: &App, query: &str) {
    let names = crate::discord_vanity::results(app);
    if query.split('&').any(|kv| kv.starts_with("download=")) {
        let mut text = names.join("\n");
        text.push('\n');
        return respond(req, 200, text.into_bytes(), "text/plain; charset=utf-8",
                       &[("Content-Disposition", "attachment; filename=\"discord_vanity_codes.txt\"")]);
    }
    respond_json(req, 200, &json!({"names": names}));
}

fn chess_config(app: &App) -> Value {
    json!({"settings": crate::chess::settings(app), "signup_url": "https://www.chess.com/register"})
}

fn chess_results(req: Request, app: &App, query: &str) {
    let names = crate::chess::results(app);
    if query.split('&').any(|kv| kv.starts_with("download=")) {
        let mut text = names.join("\n");
        text.push('\n');
        return respond(req, 200, text.into_bytes(), "text/plain; charset=utf-8",
                       &[("Content-Disposition", "attachment; filename=\"chess_usernames.txt\"")]);
    }
    respond_json(req, 200, &json!({"names": names}));
}

fn count_lines(path: &std::path::Path) -> usize {
    std::fs::read_to_string(path).map(|s| s.lines().filter(|l| !l.trim().is_empty()).count()).unwrap_or(0)
}

// ------------------------------------------------------------------ POST handlers

fn post(path: &str, body: &Map<String, Value>, app: &Shared) -> Option<Result<Value, PlanError>> {
    if let Some(r) = crate::scan::handle(path, body, app).or_else(|| crate::webhook::handle(path, body, app))
        .or_else(|| crate::ntfy::handle(path, body, app)).or_else(|| crate::roblox::handle(path, body, app))
        .or_else(|| crate::minecraft::handle(path, body, app)).or_else(|| crate::tiktok::handle(path, body, app))
        .or_else(|| crate::riot::handle(path, body, app)).or_else(|| crate::xbox::handle(path, body, app))
        .or_else(|| crate::psn::handle(path, body, app)).or_else(|| crate::x::handle(path, body, app))
        .or_else(|| crate::discord_vanity::handle(path, body, app)).or_else(|| crate::generator::handle(path, body, app))
        .or_else(|| crate::chess::handle(path, body, app)) {
        return Some(r);
    }
    Some(match path {
        "/api/update/check" => Ok(crate::update::check()),
        "/api/update/install" => crate::update::install(app),
        "/api/settings" => {
            app.store.patch(Store::clean(body));
            Ok(json!({"ok": true}))
        }
        p if p == "/api/token" || p.starts_with("/api/token/") || p.starts_with("/api/accounts/") => crate::accounts::handle(p, body, app),
        p if p.starts_with("/api/") => Err(plan_err("Not ready yet", "This part of Pro Tool isn't in the Rust version yet.")),
        _ => return None,
    })
}
