//! Checking Chess.com usernames: no account or token needed - this just calls Chess.com's own
//! public, unauthenticated Published-Data API, the same one third-party tools use to look up a
//! player's profile. A 200 means the name is taken; a 404 means it's free.
//! Runs as its own independent scan, separate from the Discord and Roblox ones.

use crate::names::{count_names, for_each_name, out_of_range, range_text, Plan};
use crate::server::{plan_err, App, PlanError, Shared};
use crate::settings::{as_text, truthy};
use rand::Rng;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

const LOOKUP_URL: &str = "https://api.chess.com/pub/player/";
const MAX_DELAY: f64 = 600.0;
const LOG_MAX: usize = 3000;

fn s<'a>(cfg: &'a Map<String, Value>, k: &str) -> &'a str {
    cfg.get(k).and_then(Value::as_str).unwrap_or("")
}

fn b(cfg: &Map<String, Value>, k: &str) -> bool {
    cfg.get(k).map(truthy).unwrap_or(false)
}

// ------------------------------------------------------------------ settings (kept under "chess" in the same file)

fn defaults() -> Map<String, Value> {
    match json!({
        "min": "4", "max": "12", "dmin": "0", "dmax": "0.1", "letters": true, "digits": false, "underscore": false, "dash": false,
        "mode": "random", "skip_known": true, "stop_after": "0", "min_rating": "0", "max_rating": "10",
        "hook_on": false, "hook_done": false, "ntfy_on": false, "ntfy_topic": "",
    }) {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

pub fn merged(app: &App) -> Map<String, Value> {
    let d = app.store.load().get("chess").and_then(Value::as_object).cloned().unwrap_or_default();
    let mut out = Map::new();
    for (k, def) in defaults() {
        let got = d.get(&k).cloned();
        let val = match (&def, got) {
            (Value::Bool(_), Some(v)) => Value::Bool(truthy(&v)),
            (Value::String(_), Some(Value::Null)) => def.clone(),
            (Value::String(_), Some(v)) => Value::String(as_text(&v)),
            (_, Some(v)) => v,
            (_, None) => def.clone(),
        };
        out.insert(k, val);
    }
    if !["random", "shortest"].contains(&out["mode"].as_str().unwrap_or("")) {
        out.insert("mode".into(), json!("random"));
    }
    out
}

fn clean(body: &Map<String, Value>) -> Map<String, Value> {
    let defs = defaults();
    let mut out = Map::new();
    for (k, def) in &defs {
        let Some(v) = body.get(k) else { continue };
        match def {
            Value::String(_) if k != "mode" => {
                if v.is_string() || v.is_number() {
                    out.insert(k.clone(), Value::String(as_text(v).chars().take(500).collect()));
                }
            }
            Value::Bool(_) => {
                out.insert(k.clone(), Value::Bool(truthy(v)));
            }
            _ => {}
        }
    }
    if let Some(Value::String(m)) = body.get("mode") {
        if ["random", "shortest"].contains(&m.as_str()) {
            out.insert("mode".into(), Value::String(m.clone()));
        }
    }
    out
}

fn patch(app: &App, changes: Map<String, Value>) {
    let mut ch = app.store.load().get("chess").and_then(Value::as_object).cloned().unwrap_or_default();
    ch.extend(changes);
    let mut m = Map::new();
    m.insert("chess".into(), Value::Object(ch));
    app.store.patch(m);
}

// ------------------------------------------------------------------ shared state

#[derive(Default, Clone, Copy)]
struct Stats {
    checked: u64,
    available: u64,
    taken: u64,
    closed: u64,
    errors: u64,
}

impl Stats {
    fn json(&self) -> Value {
        json!({"checked": self.checked, "available": self.available, "taken": self.taken, "closed": self.closed, "errors": self.errors})
    }
}

struct State {
    log: Vec<Value>,
    seq: u64,
    found: Vec<String>,
    error_names: Vec<String>,
    stats: Stats,
    status: String,
    status_kind: String,
    total: f64,
    start_time: f64,
}

pub struct Chess {
    st: Mutex<State>,
    stop: AtomicBool,
    pause: AtomicBool,
    running: AtomicBool,
    starting: Mutex<()>,
}

impl Default for Chess {
    fn default() -> Chess {
        Chess {
            st: Mutex::new(State { log: vec![], seq: 0, found: vec![], error_names: vec![], stats: Stats::default(),
                                   status: "Idle".into(), status_kind: "idle".into(), total: 0.0, start_time: 0.0 }),
            stop: AtomicBool::new(false),
            pause: AtomicBool::new(false),
            running: AtomicBool::new(false),
            starting: Mutex::new(()),
        }
    }
}

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Chess {
    pub fn running(&self) -> bool {
        self.running.load(SeqCst)
    }

    fn add_log(&self, text: &str, kind: &str) {
        let mut st = guard(&self.st);
        st.seq += 1;
        let id = st.seq;
        st.log.push(json!({"id": id, "text": text, "kind": kind}));
        if st.log.len() > LOG_MAX {
            let extra = st.log.len() - LOG_MAX;
            st.log.drain(..extra);
        }
    }

    fn wait(&self, secs: f64) {
        let end = Instant::now() + Duration::from_secs_f64(secs.max(0.0));
        while !self.stop.load(SeqCst) {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
    }

    fn wait_while_paused(&self) {
        while self.pause.load(SeqCst) && !self.stop.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

pub fn snapshot(app: &App, since: u64) -> Value {
    let ch = &app.chess;
    let st = guard(&ch.st);
    let running = ch.running();
    let paused = ch.pause.load(SeqCst);
    let elapsed = if st.start_time > 0.0 { crate::scan::now_secs() - st.start_time } else { 0.0 };
    let status = if paused && running { "Paused".to_string() } else { st.status.clone() };
    let log: Vec<&Value> = st.log.iter().filter(|e| e["id"].as_u64().unwrap_or(0) > since).collect();
    json!({"running": running, "paused": paused, "status": status, "status_kind": st.status_kind, "stats": st.stats.json(),
           "total": st.total, "elapsed": elapsed, "found": &st.found[st.found.len().saturating_sub(500)..],
           "errors_pending": st.error_names.len(),
           "log": &log[log.len().saturating_sub(600)..], "seq": st.seq})
}

// ------------------------------------------------------------------ plan

fn charset(cfg: &Map<String, Value>) -> Vec<u8> {
    let mut out = vec![];
    if b(cfg, "letters") {
        out.extend(b'a'..=b'z');
    }
    if b(cfg, "digits") {
        out.extend(b'0'..=b'9');
    }
    if b(cfg, "underscore") {
        out.push(b'_');
    }
    if b(cfg, "dash") {
        out.push(b'-');
    }
    out
}

fn rating_range(cfg: &Map<String, Value>) -> Option<(u32, u32)> {
    let n = |k: &str, d: i64| -> i64 {
        match s(cfg, k).trim() { "" => d, t => t.parse::<i64>().map(|x| x.clamp(0, 10)).unwrap_or(d) }
    };
    let (mut lo, mut hi) = (n("min_rating", 0), n("max_rating", 10));
    if lo > hi { std::mem::swap(&mut lo, &mut hi); }
    if (lo, hi) == (0, 10) { None } else { Some((lo as u32, hi as u32)) }
}

/// Chess.com also requires a name to start and end with a letter or digit, and bans all-digit
/// names - rules Chess.com enforces at signup, not Discord's/Roblox's. Those are cheap to check
/// per candidate, so invalid ones are skipped before ever hitting the API (shortcut: generated
/// candidates that fail this are simply skipped rather than reshaped to avoid them).
fn chess_valid(name: &str) -> bool {
    let b = name.as_bytes();
    let edge_ok = |c: u8| c.is_ascii_alphanumeric();
    edge_ok(b[0]) && edge_ok(b[b.len() - 1]) && !name.bytes().all(|c| c.is_ascii_digit())
}

/// Must contain / Real words / Word builder / Describe are shared with the Discord scanner - one set of
/// "what kind of names" preferences used by all three apps, same dialogs on every Search page. Only the
/// operational settings (length, charset, speed, stopping) are Chess.com's own, since Chess.com's limits
/// (3+ characters, letters/digits/_/- only, must start and end with a letter or digit) genuinely differ.
fn build_plan(app: &App, cfg: &Map<String, Value>) -> Result<Plan, PlanError> {
    let bad = || plan_err("Invalid input", "Lengths and 'stop after' must be numbers.");
    let lo: i64 = s(cfg, "min").trim().parse().map_err(|_| bad())?;
    let hi: i64 = s(cfg, "max").trim().parse().map_err(|_| bad())?;
    if lo < 3 || hi > 25 || lo > hi {
        return Err(plan_err("Invalid length", "Lengths must satisfy 3 <= min <= max <= 25."));
    }
    let stop_after = s(cfg, "stop_after").trim().parse::<i64>().map_err(|_| bad())?;
    if stop_after < 0 {
        return Err(plan_err("Invalid input", "'Stop after' can't be negative."));
    }
    let dmin: f64 = s(cfg, "dmin").trim().parse().map_err(|_| plan_err("Invalid delay", "Delay must be a number."))?;
    let dmax: f64 = s(cfg, "dmax").trim().parse().map_err(|_| plan_err("Invalid delay", "Delay must be a number."))?;
    if !(0.0 <= dmin && dmin <= dmax && dmax <= MAX_DELAY) {
        return Err(plan_err("Invalid delay", format!("Delay must satisfy 0 <= from <= to <= {MAX_DELAY}.")));
    }
    let chars = charset(cfg);
    if chars.is_empty() {
        return Err(plan_err("No characters", "Turn on at least one character type."));
    }
    let shared = app.store.merged();            // Must contain / Real words / Word builder (shared with Discord)
    let mut must = String::new();
    let raw = s(&shared, "must").trim();
    if !raw.is_empty() {
        must = crate::names::fold_text(raw).ok_or_else(|| plan_err("Must contain", "That text can only use letters a-z (accents are removed), digits and _."))?;
        if must.len() > hi as usize {
            return Err(plan_err("Must contain", format!("'{must}' has {} characters, which is longer than your max length ({hi}).", must.len())));
        }
    }
    let place = s(&shared, "place").to_string();
    let (lo, hi) = (lo as usize, hi as usize);
    let (mut wmin, mut wmax) = (1, 1);
    let mut words = None;
    let (dict_on, build_on) = (!s(&shared, "dict_lang").is_empty(), b(&shared, "build_on"));
    if dict_on || build_on {
        let e = || plan_err("Words per name", "Words per name must be whole numbers.");
        wmin = s(&shared, "wmin").trim().parse::<usize>().map_err(|_| e())?;
        wmax = s(&shared, "wmax").trim().parse::<usize>().map_err(|_| e())?;
        if !(1 <= wmin && wmin <= wmax) {
            return Err(plan_err("Words per name", "Words per name must satisfy 1 <= from <= to."));
        }
        if dict_on {
            let pool = crate::scan::dict_words(app, &shared).map_err(|e| plan_err("Dictionary", e))?;
            let skip_must = if build_on { "" } else { must.as_str() };
            words = Some(pool.iter().filter(|w| w.len() <= hi && w.as_str() != skip_must && w.bytes().all(|c| chars.contains(&c))
                                              && !w.contains('_') && !w.contains('-')).cloned().collect::<Vec<_>>());
        }
        if build_on {
            let (built, _nbase) = crate::scan::built_words(&shared, lo, hi, &must, &[], words.as_deref())?;
            words = Some(built);
            (wmin, wmax) = (1, 1);
            must.clear();
        }
    }
    let mut p = Plan { lo, hi, tot_lo: lo, tot_hi: hi, chars, place, words, wmin, wmax, must,
                       sequential: s(cfg, "mode") == "shortest" && !build_on, skip_known: b(cfg, "skip_known"),
                       dmin, dmax, delay: (dmin + dmax) / 2.0, stop_after: stop_after as u64,
                       results_file: app.store.paths.ch_results.clone(), ..Default::default() };
    p.rating = rating_range(cfg);
    if count_names(&p) == 0.0 {
        return Err(plan_err("Nothing to search", "These settings can't produce any names. Check the lengths, character types, words per name and 'must contain' text."));
    }
    Ok(p)
}

// ------------------------------------------------------------------ pacing (no artificial floor - only backs off on a real 429)

struct Pacer {
    dmin: f64,
    dmax: f64,
    factor: f64,
}

impl Pacer {
    fn new(dmin: f64, dmax: f64) -> Pacer {
        Pacer { dmin, dmax: dmax.max(dmin), factor: 1.0 }
    }

    fn gap(&self) -> f64 {
        rand::rng().random_range(self.dmin..=self.dmax) * self.factor
    }

    fn limited(&mut self, retry_after: f64) -> f64 {
        self.factor = (self.factor * 1.5).min(120.0 / self.dmax.max(0.01));
        retry_after + rand::rng().random_range(0.2..0.8)
    }

    fn eased(&mut self) {
        self.factor = (self.factor * 0.98).max(1.0);
    }
}

// ------------------------------------------------------------------ the scan

fn reset(app: &App, status: &str, total: f64) {
    let mut st = guard(&app.chess.st);
    app.chess.stop.store(false, SeqCst);
    app.chess.pause.store(false, SeqCst);
    st.error_names.clear();
    st.stats = Stats::default();
    st.total = total;
    st.start_time = crate::scan::now_secs();
    st.status = status.into();
    st.status_kind = "run".into();
}

fn finish(app: &App, status: String, kind: &str) {
    let mut st = guard(&app.chess.st);
    st.status = status;
    st.status_kind = kind.into();
}

enum Outcome {
    Available,
    Taken,
    /// A 200 whose own body says `"status":"closed"` - a name that was registered, then banned or
    /// self-deleted. Chess.com never frees it back up, but it's not an active account either, so it's
    /// worth telling apart from a normal taken name instead of lumping the two together.
    Closed,
    Error(String),
}

/// A once-registered name whose account was later banned or deleted stays taken forever - Chess.com
/// marks the player record `"status":"closed"` rather than ever going back to a 404.
fn is_closed_account(body: &str) -> bool {
    serde_json::from_str::<Value>(body).ok().and_then(|v| v.get("status").and_then(Value::as_str).map(str::to_string)) == Some("closed".into())
}

// Chess.com's Published-Data API is a plain, unauthenticated GET: 200 means the profile exists
// (name taken), 404 means nobody has it. Chess.com asks callers to send a descriptive User-Agent;
// it rate-limits under load, so a 429 backs off like the others do.
fn check(agent: &ureq::Agent, name: &str) -> Outcome {
    let mut r = match agent.get(format!("{LOOKUP_URL}{name}")).call() {
        Ok(r) => r,
        Err(e) => return Outcome::Error(format!("network error: {e}")),
    };
    match r.status().as_u16() {
        200 => {
            let text = r.body_mut().with_config().limit(1 << 20).read_to_string().unwrap_or_default();
            if is_closed_account(&text) { Outcome::Closed } else { Outcome::Taken }
        }
        404 => Outcome::Available,
        429 => Outcome::Error("rate limited".into()),
        code => {
            let text = r.body_mut().with_config().limit(1 << 20).read_to_string().unwrap_or_default();
            let msg = serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("message").map(as_text));
            Outcome::Error(msg.unwrap_or_else(|| format!("bad response (HTTP {code})")))
        }
    }
}


fn run(app: &App, p: &Plan, hooks: Vec<String>, hook_cfg: crate::webhook::HookCfg, hook_done: bool, ntfy_topic: Option<String>) {
    let ch = &app.chess;
    let agent: ureq::Agent = ureq::Agent::config_builder().tls_config(crate::accounts::tls()).http_status_as_error(false)
        .user_agent("ProTool-UsernameChecker/1 (github.com/hoqf/pro-tool-rust)")
        .timeout_global(Some(Duration::from_secs(15))).build().into();
    let mut pacer = Pacer::new(p.dmin, p.dmax);
    let rfile = p.results_file.clone();
    let checked_path = app.store.paths.ch_checked.clone();
    let mut done_before = HashSet::new();
    if p.skip_known {
        if let Ok(t) = fs::read_to_string(&checked_path) { done_before.extend(t.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from)); }
        if let Ok(t) = fs::read_to_string(&rfile) { done_before.extend(t.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from)); }
    }
    let mut checked_f = fs::OpenOptions::new().create(true).append(true).open(&checked_path).ok();
    let (mut skipped, mut low_rated, mut invalid, mut n) = (0u64, 0u64, 0u64, Stats::default());
    let mut reason = "Finished".to_string();
    let mut found_names: Vec<String> = vec![];

    for_each_name(p, &mut |name: &str| {
        if ch.stop.load(SeqCst) { reason = "Stopped".into(); return false; }
        if !chess_valid(name) { invalid += 1; return true; }
        if done_before.contains(name) { skipped += 1; return true; }
        if out_of_range(name, p.rating) { low_rated += 1; return true; }
        let outcome = loop {
            ch.wait(pacer.gap());
            ch.wait_while_paused();
            if ch.stop.load(SeqCst) { break None; }
            match check(&agent, name) {
                Outcome::Error(e) if e == "rate limited" => {
                    let wait = pacer.limited(2.0);
                    ch.add_log(&format!("Rate limited. Waiting {wait:.1}s..."), "warn");
                    ch.wait(wait);
                    continue;              // same name, tried again once the wait is over
                }
                other => { pacer.eased(); break Some(other); }
            }
        };
        let Some(outcome) = outcome else {
            reason = "Stopped".into();
            return false;
        };
        done_before.insert(name.to_string());
        match outcome {
            Outcome::Taken => {
                if let Some(f) = checked_f.as_mut() { let _ = writeln!(f, "{name}"); }
                n.taken += 1; n.checked += 1;
                let mut st = guard(&ch.st);
                st.stats.checked += 1; st.stats.taken += 1;
                drop(st);
                ch.add_log(&format!("{name}  taken"), "taken");
            }
            Outcome::Closed => {
                if let Some(f) = checked_f.as_mut() { let _ = writeln!(f, "{name}"); }
                n.taken += 1; n.checked += 1;
                let mut st = guard(&ch.st);
                st.stats.checked += 1; st.stats.closed += 1;
                drop(st);
                ch.add_log(&format!("{name}  taken (closed account)"), "closed");
            }
            Outcome::Available => {
                let saved = fs::OpenOptions::new().create(true).append(true).open(&rfile).and_then(|mut f| writeln!(f, "{name}"));
                if let Err(e) = saved {
                    ch.add_log(&format!("Couldn't save '{name}' to {}: {e}", rfile.display()), "err");
                }
                if !hooks.is_empty() {
                    crate::webhook::announce(app, &hooks, &hook_cfg, name, n.available, n.checked);
                }
                if let Some(topic) = &ntfy_topic {
                    crate::ntfy::announce(app, topic, name, n.available + 1);
                }
                found_names.push(name.to_string());
                n.available += 1; n.checked += 1;
                let mut st = guard(&ch.st);
                st.stats.checked += 1; st.stats.available += 1;
                st.found.push(name.to_string());
                drop(st);
                ch.add_log(&format!("{name}  AVAILABLE"), "ok");
                if p.stop_after > 0 && n.available >= p.stop_after {
                    reason = format!("Done: found {} name(s)", n.available);
                    ch.stop.store(true, SeqCst);
                }
            }
            Outcome::Error(e) => {
                n.errors += 1; n.checked += 1;
                let mut st = guard(&ch.st);
                st.stats.checked += 1; st.stats.errors += 1;
                if st.error_names.len() < 5000 { st.error_names.push(name.to_string()); }
                drop(st);
                ch.add_log(&format!("{name}  error: {e}"), "err");
            }
        }
        if ch.stop.load(SeqCst) {
            if reason == "Finished" { reason = "Stopped".into(); }
            return false;
        }
        true
    });
    if skipped > 0 { ch.add_log(&format!("Skipped {} names checked in earlier runs.", crate::scan::commas(skipped)), "info"); }
    if low_rated > 0 { ch.add_log(&format!("Skipped {} names not rated {}.", crate::scan::commas(low_rated), range_text(p.rating.unwrap_or((0, 10)))), "info"); }
    if invalid > 0 { ch.add_log(&format!("Skipped {} names Chess.com wouldn't allow (must start/end with a letter or digit, can't be all digits).", crate::scan::commas(invalid)), "info"); }
    if !hooks.is_empty() && hook_done {
        crate::webhook::summary(app, &hooks, hook_cfg.color, &reason, [n.checked, n.available, n.taken, n.errors], crate::scan::now_secs() - guard(&ch.st).start_time, &found_names);
    }
    finish(app, reason.split(':').next().unwrap_or("").to_string(), "idle");
    let found = guard(&ch.st).stats.available;
    ch.add_log(&format!("{reason}. {found} available name(s) saved to {}", rfile.display()), "info");
    ch.running.store(false, SeqCst);
}

fn list_plan(app: &App, list: Vec<String>) -> Plan {
    Plan { lo: 3, hi: 25, tot_lo: 3, tot_hi: 25, words: Some(list), wmin: 1, wmax: 1, place: "any".into(),
           sequential: true, results_file: app.store.paths.ch_results.clone(), ..Default::default() }
}

fn start(app: &Shared, list: Option<Vec<String>>) -> Result<Value, PlanError> {
    let Ok(_one) = app.chess.starting.try_lock() else {
        return Err(plan_err("Already running", "A scan is already starting."));
    };
    if app.chess.running() {
        return Err(plan_err("Already running", "A scan is already running."));
    }
    let cfg = merged(app);
    let p = match list {
        Some(l) => list_plan(app, l),
        None => build_plan(app, &cfg)?,
    };
    let total = count_names(&p);
    let hooks = if b(&cfg, "hook_on") {
        let urls = crate::webhook::ch_hooks(app);
        if urls.is_empty() {
            return Err(plan_err("Webhook", "Webhook notifications are on but no webhook URL is set (Webhook tab)."));
        }
        crate::webhook::check_hooks(&urls)?;
        urls
    } else {
        vec![]
    };
    let hook_cfg = crate::webhook::hook_cfg(&cfg);
    let ntfy_topic = if b(&cfg, "ntfy_on") {
        let topic = as_text(&cfg["ntfy_topic"]).trim().to_string();
        if !crate::ntfy::valid_topic(&topic) {
            return Err(plan_err("Phone notifications", "Phone notifications are on but no ntfy topic is set (Webhook tab)."));
        }
        Some(topic)
    } else {
        None
    };
    reset(app, "Scanning", total);
    app.chess.add_log(&format!("Scan started: lengths {}-{}, charset '{}', delay {}-{}s", p.tot_lo, p.tot_hi, String::from_utf8_lossy(&p.chars), p.dmin, p.dmax), "info");
    app.chess.running.store(true, SeqCst);
    let a = app.clone();
    let hook_done = b(&cfg, "hook_done");
    std::thread::spawn(move || run(&a, &p, hooks, hook_cfg, hook_done, ntfy_topic));
    Ok(json!({"ok": true, "total": total}))
}

// ------------------------------------------------------------------ requests

/// The /api/chess* requests. None = not one of these paths.
pub fn handle(path: &str, body: &Map<String, Value>, app: &Shared) -> Option<Result<Value, PlanError>> {
    let ch = &app.chess;
    let ok = || Ok(json!({"ok": true}));
    Some(match path {
        "/api/chess/settings" => { patch(app, clean(body)); ok() }
        "/api/chess/start" => (|| {
            if let Some(Value::Object(st)) = body.get("settings") {
                patch(app, clean(st));
            }
            let list = match body.get("names") {
                Some(v) if !v.is_null() => {
                    let (names, _) = crate::names::parse_name_list(&as_text(v));
                    if names.is_empty() {
                        return Err(plan_err("Check names", "No valid names in the list (3-25 characters: a-z, 0-9, _ and -)."));
                    }
                    Some(names)
                }
                _ if body.get("retry").map(truthy).unwrap_or(false) => {
                    let names: Vec<String> = guard(&ch.st).error_names.clone();
                    if names.is_empty() {
                        return Err(plan_err("Retry errors", "There are no names with errors to retry."));
                    }
                    Some(names)
                }
                _ => None,
            };
            start(app, list)
        })(),
        "/api/chess/stop" => {
            ch.stop.store(true, SeqCst);
            ch.pause.store(false, SeqCst);
            if ch.running() {
                let mut st = guard(&ch.st);
                (st.status, st.status_kind) = ("Stopping".into(), "warn".into());
            }
            ok()
        }
        "/api/chess/pause" => {
            if ch.running() {
                let now = !ch.pause.load(SeqCst);
                ch.pause.store(now, SeqCst);
                if now { ch.add_log("Paused", "warn") } else { ch.add_log("Resumed", "info") }
            }
            ok()
        }
        "/api/chess/clear_log" => { guard(&ch.st).log.clear(); ok() }
        "/api/chess/clear_found" => { guard(&ch.st).found.clear(); ok() }
        "/api/chess/forget_history" => { let _ = fs::remove_file(&app.store.paths.ch_checked); ok() }
        "/api/chess/webhook" => (|| {
            let mut urls: Vec<String> = vec![];
            for u in as_text(body.get("url").unwrap_or(&Value::Null)).split_whitespace() {
                if !urls.iter().any(|x| x == u) && urls.len() < 10 {
                    urls.push(u.into());
                }
            }
            crate::webhook::check_hooks(&urls)?;
            let mut s = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
            s.ch_hook = urls.join("\n");
            s.save(&app.store);
            ok()
        })(),
        "/api/chess/ntfy/test" => (|| {
            let topic = as_text(&merged(app)["ntfy_topic"]).trim().to_string();
            if topic.is_empty() {
                return Err(plan_err("Phone notifications", "Type a topic name first."));
            }
            if !crate::ntfy::valid_topic(&topic) {
                return Err(plan_err("Phone notifications", "Topic names can only have letters, numbers, - and _."));
            }
            Ok(crate::ntfy::test_send(&topic))
        })(),
        "/api/chess/webhook/test" => (|| {
            let urls = crate::webhook::ch_hooks(app);
            if urls.is_empty() {
                return Err(plan_err("Webhook", "Enter a webhook URL first."));
            }
            crate::webhook::check_hooks(&urls)?;
            let cfg = merged(app);
            Ok(crate::webhook::send_to(&urls, &crate::webhook::payload(&crate::webhook::hook_cfg(&cfg), &crate::webhook::hook_ctx("example", 0, 0)), "Test message"))
        })(),
        _ => return None,
    })
}

pub fn settings(app: &App) -> Value {
    Value::Object(merged(app))
}

pub fn results(app: &App) -> Vec<String> {
    fs::read_to_string(&app.store.paths.ch_results).unwrap_or_default()
        .lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}

#[cfg(test)]
mod tests {
    use super::{chess_valid, is_closed_account};

    #[test]
    fn valid_name_rules() {
        assert!(chess_valid("abc"));
        assert!(chess_valid("a1b2"));
        assert!(!chess_valid("_abc"));
        assert!(!chess_valid("abc_"));
        assert!(!chess_valid("-abc"));
        assert!(!chess_valid("abc-"));
        assert!(!chess_valid("12345"));
    }

    #[test]
    fn closed_account_detection() {
        assert!(is_closed_account(r#"{"player_id":1,"username":"cunt","status":"closed"}"#));
        assert!(!is_closed_account(r#"{"player_id":1,"username":"hikaru","status":"premium"}"#));
        assert!(!is_closed_account(r#"{"player_id":1,"username":"news","status":"staff"}"#));
        assert!(!is_closed_account("not json"));
        assert!(!is_closed_account(r#"{"player_id":1}"#));
    }
}
