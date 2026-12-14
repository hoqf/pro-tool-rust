//! Auto React: watches your own account's messages live, over Discord's real-time Gateway (the same
//! connection the web client makes), and adds one chosen emoji to each one as you send it. It only
//! ever reacts to the signed-in account's own messages, never anyone else's.
//!
//! This needs a persistent connection, unlike the rest of the app's one-off REST calls, so it's a
//! small hand-rolled WebSocket client: a plain TCP connection wrapped in TLS (native-tls, so no
//! bundled C crypto library ends up in the exe - see update.rs/accounts.rs for why that matters),
//! with a short read timeout so the one thread can both read messages and send its heartbeat on time.

use crate::server::{App, Shared};
use crate::settings::{as_text, truthy};
use serde_json::{json, Value};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tungstenite::{client, Message, WebSocket};

const GATEWAY_HOST: &str = "gateway.discord.gg";
const GATEWAY_URL: &str = "wss://gateway.discord.gg/?v=10&encoding=json";
const READ_TIMEOUT: Duration = Duration::from_millis(1000);

#[derive(Default, Clone)]
pub struct Status {
    pub connected: bool,
    pub error: String,
    pub reacted: u64,
}

#[derive(Default)]
pub struct AutoReact {
    generation: AtomicU64,   // bumped on every sync(): an old connection thread sees this and stops
    on: AtomicBool,          // kept here, not re-read from settings, so polling /api/state needs no disk read
    status: Mutex<Status>,
}

impl AutoReact {
    pub fn snapshot(&self) -> Value {
        let st = self.status.lock().unwrap_or_else(|e| e.into_inner());
        json!({"on": self.on.load(SeqCst), "connected": st.connected, "error": st.error, "reacted": st.reacted})
    }
}

fn set_status(app: &App, f: impl FnOnce(&mut Status)) {
    f(&mut app.autoreact.status.lock().unwrap_or_else(|e| e.into_inner()));
}

/// Make the live connection match what settings currently say: on/off, which account, which emoji.
/// Call this once at startup and again whenever those settings change.
pub fn sync(app: &Shared) {
    let gen = app.autoreact.generation.fetch_add(1, SeqCst) + 1;
    let cfg = app.store.merged();
    app.autoreact.on.store(truthy(&cfg["autoreact_on"]), SeqCst);
    if !truthy(&cfg["autoreact_on"]) {
        set_status(app, |s| *s = Status::default());
        return;
    }
    let emoji = as_text(&cfg["autoreact_emoji"]).trim().to_string();
    let idx: i64 = as_text(&cfg["autoreact_account"]).parse().unwrap_or(-1);
    let token = {
        let sec = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
        sec.accounts.get(idx.max(0) as usize).filter(|_| idx >= 0).map(|a| a.token.clone())
    };
    let (Some(token), false) = (token, emoji.is_empty()) else {
        set_status(app, |s| *s = Status { connected: false, error: if emoji.is_empty() {
            "Choose an emoji first.".into() } else { "Choose an account first.".into() }, reacted: 0 });
        return;
    };
    set_status(app, |s| { s.connected = false; s.error.clear(); });
    let app = app.clone();
    std::thread::spawn(move || run(app, gen, token, emoji));
}

fn still_current(app: &App, gen: u64) -> bool {
    app.autoreact.generation.load(SeqCst) == gen
}

fn run(app: Shared, gen: u64, token: String, emoji: String) {
    let mut backoff = Duration::from_secs(2);
    while still_current(&app, gen) {
        if let Err(e) = connect_and_listen(&app, gen, &token, &emoji) {
            set_status(&app, |s| { s.connected = false; s.error = e; });
        }
        if !still_current(&app, gen) {
            return;
        }
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(Duration::from_secs(60));
    }
}

/// Dials the Gateway over a hand-built TLS socket (so we control its read timeout), identifies as the
/// account, and reacts to that account's own MESSAGE_CREATE events until told to stop or disconnected.
fn connect_and_listen(app: &Shared, gen: u64, token: &str, emoji: &str) -> Result<(), String> {
    // who we are: also doubles as checking the token works before opening a Gateway connection
    let (status, body) = crate::accounts::get(crate::accounts::ME_URL, Some(token), 12).map_err(|e| e.to_string())?;
    if status != 200 {
        return Err(crate::accounts::token_problem(status, &body));
    }
    let my_id = serde_json::from_str::<Value>(&body).ok().and_then(|v| v["id"].as_str().map(str::to_string))
        .ok_or("couldn't read the account's own ID")?;

    let tcp = TcpStream::connect((GATEWAY_HOST, 443)).map_err(|e| e.to_string())?;
    tcp.set_read_timeout(Some(READ_TIMEOUT)).map_err(|e| e.to_string())?;
    tcp.set_nodelay(true).ok();
    let connector = native_tls::TlsConnector::new().map_err(|e| e.to_string())?;
    let tls = connector.connect(GATEWAY_HOST, tcp).map_err(|e| e.to_string())?;
    let req = tungstenite::http::Request::builder().uri(GATEWAY_URL)
        .header("Host", GATEWAY_HOST).header("User-Agent", "Mozilla/5.0")
        .header("Connection", "Upgrade").header("Upgrade", "websocket").header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", tungstenite::handshake::client::generate_key())
        .body(()).map_err(|e| e.to_string())?;
    let (mut ws, _) = client(req, tls).map_err(|e| e.to_string())?;

    let mut heartbeat_due: Option<Instant> = None;
    let mut seq: Option<i64> = None;
    let mut identified = false;

    loop {
        if !still_current(app, gen) {
            let _ = ws.close(None);
            return Ok(());
        }
        if let Some(due) = heartbeat_due {
            if Instant::now() >= due {
                send(&mut ws, &json!({"op": 1, "d": seq}))?;
                heartbeat_due = Some(Instant::now() + Duration::from_millis(45_000));
            }
        }
        let msg = match ws.read() {
            Ok(m) => m,
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
            Err(e) => return Err(e.to_string()),
        };
        let Message::Text(text) = msg else { continue };
        let Ok(d) = serde_json::from_str::<Value>(&text) else { continue };
        if let Some(s) = d["s"].as_i64() {
            seq = Some(s);
        }
        match d["op"].as_i64() {
            Some(10) => {   // Hello: how often to heartbeat, then identify
                let ms = d["d"]["heartbeat_interval"].as_u64().unwrap_or(41_250);
                heartbeat_due = Some(Instant::now() + Duration::from_millis(ms));
                send(&mut ws, &identify(token))?;
            }
            Some(9) => return Err("Discord ended the session; reconnecting".into()),   // Invalid Session
            Some(7) => return Err("Discord asked for a fresh connection".into()),       // Reconnect
            Some(0) => match d["t"].as_str() {
                Some("READY") => { identified = true; set_status(app, |s| { s.connected = true; s.error.clear(); }); }
                Some("MESSAGE_CREATE") if identified => {
                    if d["d"]["author"]["id"].as_str() == Some(my_id.as_str()) {
                        react(app, &d["d"], emoji);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
}

fn send(ws: &mut WebSocket<native_tls::TlsStream<TcpStream>>, v: &Value) -> Result<(), String> {
    ws.send(Message::Text(v.to_string().into())).map_err(|e| e.to_string())
}

/// The web client's identify shape for a user token: no "intents" (that's bot-only).
fn identify(token: &str) -> Value {
    json!({"op": 2, "d": {
        "token": token,
        "capabilities": 8189,
        "properties": {"os": "Windows", "browser": "Chrome", "device": "", "system_locale": "en-US",
                        "browser_user_agent": "Mozilla/5.0", "browser_version": "", "os_version": "10",
                        "referrer": "", "referring_domain": "", "release_channel": "stable"},
        "presence": {"status": "online", "since": 0, "activities": [], "afk": false},
        "compress": false, "client_state": {"guild_versions": {}}
    }})
}

fn react(app: &App, msg: &Value, emoji: &str) {
    let (Some(ch), Some(id)) = (msg["channel_id"].as_str(), msg["id"].as_str()) else { return };
    let enc = percent_encode(emoji);
    let url = format!("https://discord.com/api/v9/channels/{ch}/messages/{id}/reactions/{enc}/@me");
    let ok = crate::accounts::agent().put(&url).header("Content-Type", "application/json")
        .config().timeout_global(Some(Duration::from_secs(10))).http_status_as_error(false)
        .build().send_empty().map(|r| r.status().is_success()).unwrap_or(false);
    if ok {
        set_status(app, |s| s.reacted += 1);
    }
}

fn percent_encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b':') {
        (b as char).to_string()
    } else {
        format!("%{b:02X}")
    }).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn encodes_unicode_and_custom_emoji() {
        assert_eq!(super::percent_encode("rooThink:123"), "rooThink:123");
        assert_eq!(super::percent_encode("\u{1F44D}"), "%F0%9F%91%8D");   // 👍 as UTF-8 bytes
    }
}
