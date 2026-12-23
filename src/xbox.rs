//! Checking Xbox gamertags. Xbox has no public "is this taken" endpoint - the real one
//! (profile.xboxlive.com) needs a genuine Xbox Live token, so this signs in with a Microsoft
//! account (see msauth.rs) instead of a pasted API key. 200 means the gamertag exists (taken),
//! 404 means it doesn't (available). The Microsoft refresh token is stored encrypted and renews
//! the Xbox Live session on its own; if that session is rejected mid-scan, one fresh refresh is
//! tried before giving up. Gamertags can technically include spaces, but to keep name generation
//! simple this only generates letters/digits (shortcut: no spaces; upgrade if that's ever wanted).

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

const MAX_DELAY: f64 = 600.0;
const LOG_MAX: usize = 3000;
const TEST_PACE: f64 = 0.1;

fn s<'a>(cfg: &'a Map<String, Value>, k: &str) -> &'a str {
    cfg.get(k).and_then(Value::as_str).unwrap_or("")
}

fn b(cfg: &Map<String, Value>, k: &str) -> bool {
    cfg.get(k).map(truthy).unwrap_or(false)
}

// ------------------------------------------------------------------ settings

fn defaults() -> Map<String, Value> {
    match json!({
        "min": "3", "max": "12", "dmin": "1.2", "dmax": "3", "letters": true, "digits": true,
        "mode": "random", "skip_known": true, "stop_after": "0", "min_rating": "0", "max_rating": "10",
        "hook_on": false, "hook_done": false, "ntfy_on": false, "ntfy_topic": "",
    }) {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

pub fn merged(app: &App) -> Map<String, Value> {
    let d = app.store.load().get("xbox").and_then(Value::as_object).cloned().unwrap_or_default();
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
    let mut xb = app.store.load().get("xbox").and_then(Value::as_object).cloned().unwrap_or_default();
    xb.extend(changes);
    let mut m = Map::new();
    m.insert("xbox".into(), Value::Object(xb));
    app.store.patch(m);
}

// ------------------------------------------------------------------ shared state

#[derive(Default, Clone, Copy)]
struct Stats {
    checked: u64,
    available: u64,
    taken: u64,
    errors: u64,
}

impl Stats {
    fn json(&self) -> Value {
        json!({"checked": self.checked, "available": self.available, "taken": self.taken, "errors": self.errors})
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

#[derive(Default)]
pub struct Xbox {
    st: Mutex<State>,
    stop: AtomicBool,
    pause: AtomicBool,
    running: AtomicBool,
    starting: Mutex<()>,
    /// The live Xbox Live session (XSTS token + user hash), cached so most checks don't need to
    /// redo the sign-in chain. None until a sign-in or a lazy refresh fills it.
    session: Mutex<Option<crate::msauth::Session>>,
    /// The signed-in gamertag, just for display - fetched once right after signing in.
    signed_in_as: Mutex<String>,
}

impl Default for State {
    fn default() -> State {
        State { log: vec![], seq: 0, found: vec![], error_names: vec![], stats: Stats::default(),
                status: "Idle".into(), status_kind: "idle".into(), total: 0.0, start_time: 0.0 }
    }
}

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Xbox {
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
    let xb = &app.xbox;
    let st = guard(&xb.st);
    let running = xb.running();
    let paused = xb.pause.load(SeqCst);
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

/// Gamertag, 1-15 characters (Xbox's own limit; this only generates letters/digits - see the
/// module note). Must contain / Real words / Word builder are shared with Discord, filtered the
/// same way as the Riot checker since Xbox gamertags can't use underscore or period either.
fn build_plan(app: &App, cfg: &Map<String, Value>) -> Result<Plan, PlanError> {
    let bad = || plan_err("Invalid input", "Lengths and 'stop after' must be numbers.");
    let lo: i64 = s(cfg, "min").trim().parse().map_err(|_| bad())?;
    let hi: i64 = s(cfg, "max").trim().parse().map_err(|_| bad())?;
    if lo < 1 || hi > 15 || lo > hi {
        return Err(plan_err("Invalid length", "Lengths must satisfy 1 <= min <= max <= 15 (Xbox's gamertag limit)."));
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
    let shared = app.store.merged();
    let mut must = String::new();
    let raw = s(&shared, "must").trim();
    if !raw.is_empty() {
        must = crate::names::fold_text(raw).ok_or_else(|| plan_err("Must contain", "That text can only use letters a-z (accents are removed), digits, _ and . (no two periods in a row)."))?;
        if !must.bytes().all(|c| chars.contains(&c)) {
            return Err(plan_err("Must contain", "Xbox gamertags are letters and digits only here - '_' and '.' can't be used."));
        }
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
            words = Some(pool.iter().filter(|w| w.len() <= hi && w.as_str() != skip_must && w.bytes().all(|c| chars.contains(&c))).cloned().collect::<Vec<_>>());
        }
        if build_on {
            let (built, _nbase) = crate::scan::built_words(&shared, lo, hi, &must, &[], words.as_deref())?;
            words = Some(built.into_iter().filter(|w| w.bytes().all(|c| chars.contains(&c))).collect());
            (wmin, wmax) = (1, 1);
            must.clear();
        }
        if words.as_ref().is_some_and(Vec::is_empty) {
            return Err(plan_err("Nothing to search", "None of those words are letters/digits only, which is all this generates."));
        }
    }
    let mut p = Plan { lo, hi, tot_lo: lo, tot_hi: hi, chars, place, words, wmin, wmax, must,
                       sequential: s(cfg, "mode") == "shortest" && !build_on, skip_known: b(cfg, "skip_known"),
                       dmin, dmax, delay: (dmin + dmax) / 2.0, stop_after: stop_after as u64,
                       ..Default::default() };
    p.rating = rating_range(cfg);
    if count_names(&p) == 0.0 {
        return Err(plan_err("Nothing to search", "These settings can't produce any names. Check the lengths, character types, words per name and 'must contain' text."));
    }
    Ok(p)
}

// ------------------------------------------------------------------ the Xbox Live session

/// A ready-to-use auth header, signing in or refreshing first if needed. The Microsoft refresh
/// token rotates every use, so the new one is saved right away.
fn ensure_session(app: &App) -> Result<String, String> {
    if let Some(sess) = guard(&app.xbox.session).as_ref() {
        return Ok(sess.auth_header());
    }
    refresh_session(app)
}

fn refresh_session(app: &App) -> Result<String, String> {
    let token = app.secrets.lock().unwrap_or_else(|e| e.into_inner()).xbox_refresh.clone();
    if token.is_empty() {
        return Err("Not signed in. Sign in with Microsoft first (Webhook tab).".into());
    }
    let sess = crate::msauth::refresh(&token)?;
    let header = sess.auth_header();
    {
        let mut sec = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
        sec.xbox_refresh = sess.ms_refresh.clone();
        sec.save(&app.store);
    }
    *guard(&app.xbox.session) = Some(sess);
    Ok(header)
}

fn forget_session(app: &App) {
    *guard(&app.xbox.session) = None;
    *guard(&app.xbox.signed_in_as) = String::new();
    let mut sec = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
    sec.xbox_refresh.clear();
    sec.save(&app.store);
}

/// A GET on profile.xboxlive.com with the extra headers it needs beyond accounts::get()'s plain auth GET.
fn xbl_get(url: &str, auth: &str) -> Result<(u16, String), String> {
    let mut r = crate::accounts::agent().get(url).header("Authorization", auth)
        .header("x-xbl-contract-version", "3").header("Accept-Language", "en-US")
        .config().timeout_global(Some(Duration::from_secs(15))).http_status_as_error(false)
        .build().call().map_err(|e| e.to_string())?;
    let status = r.status().as_u16();
    Ok((status, r.body_mut().with_config().limit(1 << 20).read_to_string().unwrap_or_default()))
}

fn own_gamertag(auth: &str) -> Result<String, String> {
    let (_status, body) = xbl_get("https://profile.xboxlive.com/users/me/profile/settings?settings=Gamertag", auth)?;
    let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    v["profileUsers"][0]["settings"].as_array().into_iter().flatten()
        .find(|s| s["id"] == "Gamertag").and_then(|s| s["value"].as_str()).map(String::from)
        .ok_or_else(|| "couldn't read the gamertag back".to_string())
}

/// Finishes a sign-in: trades the code for a session, caches it, and looks up the gamertag to show.
fn complete_sign_in(app: &App, code: &str) -> Result<String, String> {
    let sess = crate::msauth::sign_in(code)?;
    let header = sess.auth_header();
    let gamertag = own_gamertag(&header)?;
    {
        let mut sec = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
        sec.xbox_refresh = sess.ms_refresh.clone();
        sec.save(&app.store);
    }
    *guard(&app.xbox.session) = Some(sess);
    *guard(&app.xbox.signed_in_as) = gamertag.clone();
    Ok(gamertag)
}

// ------------------------------------------------------------------ pacing (also backs off on a 429)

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
    let mut st = guard(&app.xbox.st);
    app.xbox.stop.store(false, SeqCst);
    app.xbox.pause.store(false, SeqCst);
    st.error_names.clear();
    st.stats = Stats::default();
    st.total = total;
    st.start_time = crate::scan::now_secs();
    st.status = status.into();
    st.status_kind = "run".into();
}

fn finish(app: &App, status: String, kind: &str) {
    let mut st = guard(&app.xbox.st);
    st.status = status;
    st.status_kind = kind.into();
}

enum Outcome {
    Available,
    Taken,
    NeedsSignIn,
    Error(String),
}

/// GET profile.xboxlive.com/users/gt({name})/profile/settings: 200 = exists (taken), 404 = not
/// found (available), 401 = the session's gone stale (one refresh is tried, see run()), 429 = rate
/// limited (back off and retry). Anything else is logged and counted as an error for that name.
fn check(auth: &str, name: &str) -> Outcome {
    let url = format!("https://profile.xboxlive.com/users/gt({name})/profile/settings?settings=Gamertag");
    match xbl_get(&url, auth) {
        Ok((200, _)) => Outcome::Taken,
        Ok((404, _)) => Outcome::Available,
        Ok((401, _)) => Outcome::NeedsSignIn,
        Ok((429, _)) => Outcome::Error("rate limited".into()),
        Ok((code, _)) => Outcome::Error(format!("bad response (HTTP {code})")),
        Err(e) => Outcome::Error(format!("network error: {e}")),
    }
}

fn run_test(app: &App, p: &Plan) {
    let xb = &app.xbox;
    let mut reason = "Finished".to_string();
    let mut low = 0u64;
    for_each_name(p, &mut |name: &str| {
        if name.bytes().all(|b| b.is_ascii_digit()) { return true; }   // Xbox gamertags need at least one letter
        if out_of_range(name, p.rating) { low += 1; return true; }
        if xb.stop.load(SeqCst) { reason = "Stopped".into(); return false; }
        guard(&xb.st).stats.checked += 1;
        xb.add_log(name, "test");
        xb.wait(TEST_PACE);
        true
    });
    finish(app, format!("Test {}", reason.split(':').next().unwrap_or("").to_lowercase()), "idle");
    if low > 0 {
        xb.add_log(&format!("Skipped {} names not rated {}.", crate::scan::commas(low), range_text(p.rating.unwrap_or((0, 10)))), "info");
    }
    let checked = guard(&xb.st).stats.checked;
    xb.add_log(&format!("Test mode {}: {} name(s) generated. Nothing was checked.", reason.to_lowercase(), crate::scan::commas(checked)), "info");
    xb.running.store(false, SeqCst);
}

fn run(app: &App, p: &Plan, mut auth: String, hooks: Vec<String>, hook_cfg: crate::webhook::HookCfg, hook_done: bool, ntfy_topic: Option<String>) {
    let xb = &app.xbox;
    let mut pacer = Pacer::new(p.dmin, p.dmax);
    let rfile = p.results_file.clone();
    let checked_path = app.store.paths.xb_checked.clone();
    let mut done_before = HashSet::new();
    if p.skip_known {
        if let Ok(t) = fs::read_to_string(&checked_path) { done_before.extend(t.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from)); }
        if let Ok(t) = fs::read_to_string(&rfile) { done_before.extend(t.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from)); }
    }
    let mut checked_f = fs::OpenOptions::new().create(true).append(true).open(&checked_path).ok();
    let (mut skipped, mut low_rated, mut n) = (0u64, 0u64, Stats::default());
    let mut reason = "Finished".to_string();
    let mut found_names: Vec<String> = vec![];
    let mut refreshed_once = false;

    for_each_name(p, &mut |name: &str| {
        if xb.stop.load(SeqCst) { reason = "Stopped".into(); return false; }
        if done_before.contains(name) { skipped += 1; return true; }
        if name.bytes().all(|b| b.is_ascii_digit()) { skipped += 1; return true; }   // Xbox gamertags need at least one letter
        if out_of_range(name, p.rating) { low_rated += 1; return true; }
        let outcome = loop {
            xb.wait(pacer.gap());
            xb.wait_while_paused();
            if xb.stop.load(SeqCst) { break None; }
            match check(&auth, name) {
                Outcome::Error(e) if e == "rate limited" => {
                    let wait = pacer.limited(3.0);
                    xb.add_log(&format!("Rate limited. Waiting {wait:.1}s..."), "warn");
                    xb.wait(wait);
                    continue;
                }
                Outcome::NeedsSignIn if !refreshed_once => {
                    refreshed_once = true;
                    match refresh_session(app) {
                        Ok(new_auth) => { auth = new_auth; continue; }
                        Err(e) => break Some(Outcome::Error(format!("sign-in expired and couldn't renew: {e}"))),
                    }
                }
                other => { pacer.eased(); break Some(other); }
            }
        };
        let Some(outcome) = outcome else {
            reason = "Stopped".into();
            return false;
        };
        match outcome {
            Outcome::NeedsSignIn => {
                xb.add_log("Xbox Live signed you out and signing in again didn't work. Sign in again on the Webhook tab.", "err");
                reason = "Stopped: signed out".into();
                xb.stop.store(true, SeqCst);
                return false;
            }
            Outcome::Taken => {
                done_before.insert(name.to_string());
                if let Some(f) = checked_f.as_mut() { let _ = writeln!(f, "{name}"); }
                n.taken += 1; n.checked += 1;
                let mut st = guard(&xb.st);
                st.stats.checked += 1; st.stats.taken += 1;
                drop(st);
                xb.add_log(&format!("{name}  taken"), "taken");
            }
            Outcome::Available => {
                done_before.insert(name.to_string());
                let saved = fs::OpenOptions::new().create(true).append(true).open(&rfile).and_then(|mut f| writeln!(f, "{name}"));
                if let Err(e) = saved {
                    xb.add_log(&format!("Couldn't save '{name}' to {}: {e}", rfile.display()), "err");
                }
                if !hooks.is_empty() {
                    crate::webhook::announce(app, &hooks, &hook_cfg, name, n.available, n.checked);
                }
                if let Some(topic) = &ntfy_topic {
                    crate::ntfy::announce(app, topic, name, n.available + 1);
                }
                found_names.push(name.to_string());
                n.available += 1; n.checked += 1;
                let mut st = guard(&xb.st);
                st.stats.checked += 1; st.stats.available += 1;
                st.found.push(name.to_string());
                drop(st);
                xb.add_log(&format!("{name}  AVAILABLE"), "ok");
                if p.stop_after > 0 && n.available >= p.stop_after {
                    reason = format!("Done: found {} name(s)", n.available);
                    xb.stop.store(true, SeqCst);
                }
            }
            Outcome::Error(e) => {
                n.errors += 1; n.checked += 1;
                let mut st = guard(&xb.st);
                st.stats.checked += 1; st.stats.errors += 1;
                if st.error_names.len() < 5000 { st.error_names.push(name.to_string()); }
                drop(st);
                xb.add_log(&format!("{name}  error: {e}"), "err");
            }
        }
        if xb.stop.load(SeqCst) {
            if reason == "Finished" { reason = "Stopped".into(); }
            return false;
        }
        true
    });
    if skipped > 0 { xb.add_log(&format!("Skipped {} names checked in earlier runs.", crate::scan::commas(skipped)), "info"); }
    if low_rated > 0 { xb.add_log(&format!("Skipped {} names not rated {}.", crate::scan::commas(low_rated), range_text(p.rating.unwrap_or((0, 10)))), "info"); }
    if !hooks.is_empty() && hook_done {
        crate::webhook::summary(app, &hooks, hook_cfg.color, &reason, [n.checked, n.available, n.taken, n.errors], crate::scan::now_secs() - guard(&xb.st).start_time, &found_names);
    }
    finish(app, reason.split(':').next().unwrap_or("").to_string(), "idle");
    let found = guard(&xb.st).stats.available;
    xb.add_log(&format!("{reason}. {found} available gamertag(s) saved to {}", rfile.display()), "info");
    xb.running.store(false, SeqCst);
}

/// A pasted list: letters/digits only, 1-15 characters each.
fn list_plan(list: Vec<String>) -> Plan {
    let list: Vec<String> = list.into_iter()
        .filter(|w| (1..=15).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_alphanumeric())).collect();
    Plan { lo: 1, hi: 15, tot_lo: 1, tot_hi: 15, words: Some(list), wmin: 1, wmax: 1, place: "any".into(),
           sequential: true, ..Default::default() }
}

fn start(app: &Shared, list: Option<Vec<String>>) -> Result<Value, PlanError> {
    let Ok(_one) = app.xbox.starting.try_lock() else {
        return Err(plan_err("Already running", "A scan is already starting."));
    };
    if app.xbox.running() {
        return Err(plan_err("Already running", "A scan is already running."));
    }
    let cfg = merged(app);
    let mut p = match list {
        Some(l) => list_plan(l),
        None => build_plan(app, &cfg)?,
    };
    p.results_file = app.store.paths.xb_results.clone();
    let total = count_names(&p);
    let main_cfg = app.store.merged();
    let test_mode = b(&main_cfg, "test_mode");
    if test_mode {
        reset(app, "Test mode", total);
        app.xbox.add_log(&format!("TEST MODE: generating names, lengths {}-{}. Nothing is checked, and Xbox isn't contacted.", p.tot_lo, p.tot_hi), "warn");
        app.xbox.running.store(true, SeqCst);
        let a = app.clone();
        std::thread::spawn(move || run_test(&a, &p));
        return Ok(json!({"ok": true, "total": total, "test": true}));
    }
    let auth = ensure_session(app).map_err(|e| plan_err("Not signed in", e))?;
    let hooks = if b(&cfg, "hook_on") {
        let urls = crate::webhook::xb_hooks(app);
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
    app.xbox.add_log(&format!("Scan started: lengths {}-{}, charset '{}', delay {}-{}s", p.tot_lo, p.tot_hi, String::from_utf8_lossy(&p.chars), p.dmin, p.dmax), "info");
    app.xbox.running.store(true, SeqCst);
    let a = app.clone();
    let hook_done = b(&cfg, "hook_done");
    std::thread::spawn(move || run(&a, &p, auth, hooks, hook_cfg, hook_done, ntfy_topic));
    Ok(json!({"ok": true, "total": total}))
}

// ------------------------------------------------------------------ requests

/// The /api/xbox* requests. None = not one of these paths.
pub fn handle(path: &str, body: &Map<String, Value>, app: &Shared) -> Option<Result<Value, PlanError>> {
    let xb = &app.xbox;
    let ok = || Ok(json!({"ok": true}));
    Some(match path {
        "/api/xbox/settings" => { patch(app, clean(body)); ok() }
        "/api/xbox/start" => (|| {
            if let Some(Value::Object(st)) = body.get("settings") {
                patch(app, clean(st));
            }
            let list = match body.get("names") {
                Some(v) if !v.is_null() => {
                    let (names, _) = crate::names::parse_name_list(&as_text(v));
                    let names: Vec<String> = names.into_iter()
                        .filter(|w| (1..=15).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_alphanumeric())).collect();
                    if names.is_empty() {
                        return Err(plan_err("Check names", "No valid gamertags in the list (1-15 letters/digits each)."));
                    }
                    Some(names)
                }
                _ if body.get("retry").map(truthy).unwrap_or(false) => {
                    let names: Vec<String> = guard(&xb.st).error_names.clone();
                    if names.is_empty() {
                        return Err(plan_err("Retry errors", "There are no names with errors to retry."));
                    }
                    Some(names)
                }
                _ => None,
            };
            start(app, list)
        })(),
        "/api/xbox/stop" => {
            xb.stop.store(true, SeqCst);
            xb.pause.store(false, SeqCst);
            if xb.running() {
                let mut st = guard(&xb.st);
                (st.status, st.status_kind) = ("Stopping".into(), "warn".into());
            }
            ok()
        }
        "/api/xbox/pause" => {
            if xb.running() {
                let now = !xb.pause.load(SeqCst);
                xb.pause.store(now, SeqCst);
                if now { xb.add_log("Paused", "warn") } else { xb.add_log("Resumed", "info") }
            }
            ok()
        }
        "/api/xbox/clear_log" => { guard(&xb.st).log.clear(); ok() }
        "/api/xbox/clear_found" => { guard(&xb.st).found.clear(); ok() }
        "/api/xbox/forget_history" => { let _ = fs::remove_file(&app.store.paths.xb_checked); ok() }
        "/api/xbox/signin" => (|| {
            let code = crate::window::request_sign_in().map_err(|e| plan_err("Sign-in", e))?;
            let gamertag = complete_sign_in(app, &code).map_err(|e| plan_err("Sign-in", e))?;
            Ok(json!({"ok": true, "gamertag": gamertag}))
        })(),
        "/api/xbox/signout" => { forget_session(app); ok() }
        "/api/xbox/webhook" => (|| {
            let mut urls: Vec<String> = vec![];
            for u in as_text(body.get("url").unwrap_or(&Value::Null)).split_whitespace() {
                if !urls.iter().any(|x| x == u) && urls.len() < 10 {
                    urls.push(u.into());
                }
            }
            crate::webhook::check_hooks(&urls)?;
            let mut s = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
            s.xb_hook = urls.join("\n");
            s.save(&app.store);
            ok()
        })(),
        "/api/xbox/ntfy/test" => (|| {
            let topic = as_text(&merged(app)["ntfy_topic"]).trim().to_string();
            if topic.is_empty() {
                return Err(plan_err("Phone notifications", "Type a topic name first."));
            }
            if !crate::ntfy::valid_topic(&topic) {
                return Err(plan_err("Phone notifications", "Topic names can only have letters, numbers, - and _."));
            }
            Ok(crate::ntfy::test_send(&topic))
        })(),
        "/api/xbox/webhook/test" => (|| {
            let urls = crate::webhook::xb_hooks(app);
            if urls.is_empty() {
                return Err(plan_err("Webhook", "Enter a webhook URL first."));
            }
            crate::webhook::check_hooks(&urls)?;
            let cfg = merged(app);
            Ok(crate::webhook::send_to(&urls, &crate::webhook::payload(&crate::webhook::hook_cfg(&cfg), &crate::webhook::hook_ctx("ExampleTag", 0, 0)), "Test message"))
        })(),
        _ => return None,
    })
}

pub fn settings(app: &App) -> Value {
    Value::Object(merged(app))
}

pub fn results(app: &App) -> Vec<String> {
    fs::read_to_string(&app.store.paths.xb_results).unwrap_or_default()
        .lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}

/// Whether we're signed in, and as what - for the Webhook page and the config payload. Doesn't
/// touch the network; the gamertag shown is whatever was cached at sign-in (or app start).
pub fn account(app: &App) -> Value {
    let signed_in = !app.secrets.lock().unwrap_or_else(|e| e.into_inner()).xbox_refresh.is_empty();
    json!({"signed_in": signed_in, "gamertag": guard(&app.xbox.signed_in_as).clone()})
}

/// Called once at startup if a refresh token is already saved, so "Signed in as ..." shows up
/// without the user having to start a scan first.
pub fn warm_start(app: &Shared) {
    let has_token = !app.secrets.lock().unwrap_or_else(|e| e.into_inner()).xbox_refresh.is_empty();
    if !has_token {
        return;
    }
    let a = app.clone();
    std::thread::spawn(move || {
        if let Ok(auth) = ensure_session(&a) {
            if let Ok(gamertag) = own_gamertag(&auth) {
                *guard(&a.xbox.signed_in_as) = gamertag;
            }
        }
    });
}
