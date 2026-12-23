//! Checking claude.ai public-profile handles (claude.ai/u/NAME): unlike every other app here, Claude's
//! own availability check requires being signed in - there's no public, unauthenticated endpoint. The
//! user pastes their own session cookie and org id (copied from their signed-in browser's devtools) in
//! the Account tab; this app replays them exactly as the browser would, never anything typed in by us.
//! Runs as its own independent scan, separate from the other apps.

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

const CHECK_URL: &str = "https://claude.ai/api/account/profile_handle/check";
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36";
const MAX_DELAY: f64 = 600.0;
const LOG_MAX: usize = 3000;
const TEST_PACE: f64 = 0.1;

fn s<'a>(cfg: &'a Map<String, Value>, k: &str) -> &'a str {
    cfg.get(k).and_then(Value::as_str).unwrap_or("")
}

fn b(cfg: &Map<String, Value>, k: &str) -> bool {
    cfg.get(k).map(truthy).unwrap_or(false)
}

// ------------------------------------------------------------------ settings (kept under "cl" in the same file)

fn defaults() -> Map<String, Value> {
    match json!({
        "min": "2", "max": "30", "dmin": "1", "dmax": "3", "letters": true, "digits": false, "hyphen": false,
        "mode": "random", "skip_known": true, "stop_after": "0", "min_rating": "0", "max_rating": "10",
        "hook_on": false, "hook_done": false, "ntfy_on": false, "ntfy_topic": "",
    }) {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

pub fn merged(app: &App) -> Map<String, Value> {
    let d = app.store.load().get("cl").and_then(Value::as_object).cloned().unwrap_or_default();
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
    let mut cl = app.store.load().get("cl").and_then(Value::as_object).cloned().unwrap_or_default();
    cl.extend(changes);
    let mut m = Map::new();
    m.insert("cl".into(), Value::Object(cl));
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

pub struct ClaudeHandle {
    st: Mutex<State>,
    stop: AtomicBool,
    pause: AtomicBool,
    running: AtomicBool,
    starting: Mutex<()>,
}

impl Default for ClaudeHandle {
    fn default() -> ClaudeHandle {
        ClaudeHandle {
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

impl ClaudeHandle {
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
    let cl = &app.cl;
    let st = guard(&cl.st);
    let running = cl.running();
    let paused = cl.pause.load(SeqCst);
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
    if b(cfg, "hyphen") {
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

/// Must contain / Real words / Word builder are shared with Discord's own username scanner - the same
/// "what kind of names" settings used by every app - but since a Claude handle can't contain '_' or '.',
/// anything generated is filtered down to letters/digits/hyphen only. 2-30 characters is Claude's own
/// handle limit.
fn build_plan(app: &App, cfg: &Map<String, Value>) -> Result<Plan, PlanError> {
    let bad = || plan_err("Invalid input", "Lengths and 'stop after' must be numbers.");
    let lo: i64 = s(cfg, "min").trim().parse().map_err(|_| bad())?;
    let hi: i64 = s(cfg, "max").trim().parse().map_err(|_| bad())?;
    if lo < 2 || hi > 30 || lo > hi {
        return Err(plan_err("Invalid length", "Lengths must satisfy 2 <= min <= max <= 30 (Claude's handle limit)."));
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
        must = crate::names::fold_text(raw).ok_or_else(|| plan_err("Must contain", "That text can only use letters a-z (accents are removed), digits, _ and . (no two periods in a row)."))?;
        if !must.bytes().all(|c| chars.contains(&c)) {
            return Err(plan_err("Must contain", "Claude handles are letters, digits and - only - '_' and '.' can't be used here."));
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
            return Err(plan_err("Nothing to search", "None of those words are letters/digits/hyphen only, which is all a Claude handle can use."));
        }
    }
    let mut p = Plan { lo, hi, tot_lo: lo, tot_hi: hi, chars, place, words, wmin, wmax, must,
                       sequential: s(cfg, "mode") == "shortest" && !build_on, skip_known: b(cfg, "skip_known"),
                       dmin, dmax, delay: (dmin + dmax) / 2.0, stop_after: stop_after as u64,
                       results_file: app.store.paths.cl_results.clone(), ..Default::default() };
    p.rating = rating_range(cfg);
    if count_names(&p) == 0.0 {
        return Err(plan_err("Nothing to search", "These settings can't produce any names. Check the lengths, character types, words per name and 'must contain' text."));
    }
    Ok(p)
}

// ------------------------------------------------------------------ pacing (also backs off when a response looks blocked)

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
    let mut st = guard(&app.cl.st);
    app.cl.stop.store(false, SeqCst);
    app.cl.pause.store(false, SeqCst);
    st.error_names.clear();
    st.stats = Stats::default();
    st.total = total;
    st.start_time = crate::scan::now_secs();
    st.status = status.into();
    st.status_kind = "run".into();
}

fn finish(app: &App, status: String, kind: &str) {
    let mut st = guard(&app.cl.st);
    st.status = status;
    st.status_kind = kind.into();
}

enum Outcome {
    Available,
    Taken,
    Error(String),
}

// POST /api/account/profile_handle/check?org=<id>, body {"handle":NAME}, with the user's own session
// cookie - the same request claude.ai's own profile-creation page makes as you type a handle. Returns
// {"available":bool}. A 401/403 means the cookie has expired and needs to be pasted in again.
fn check(agent: &ureq::Agent, name: &str, cookie: &str, org: &str) -> Outcome {
    let url = format!("{CHECK_URL}?org={org}");
    let body = json!({"handle": name}).to_string();
    let mut r = match agent.post(&url).header("User-Agent", USER_AGENT).header("Content-Type", "application/json")
        .header("Cookie", cookie).send(body.as_str()) {
        Ok(r) => r,
        Err(e) => return Outcome::Error(format!("network error: {e}")),
    };
    let status = r.status().as_u16();
    if status == 401 || status == 403 {
        return Outcome::Error("session expired - paste a fresh cookie in the Account tab".into());
    }
    if status == 429 {
        return Outcome::Error("rate limited".into());
    }
    if status != 200 {
        return Outcome::Error(format!("bad response (HTTP {status})"));
    }
    let text = match r.body_mut().with_config().limit(1 << 16).read_to_string() {
        Ok(t) => t,
        Err(e) => return Outcome::Error(format!("couldn't read response: {e}")),
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return Outcome::Error("rate limited".into());   // not JSON - likely a block/captcha page, back off like a 429
    };
    match v.get("available").and_then(Value::as_bool) {
        Some(true) => Outcome::Available,
        Some(false) => Outcome::Taken,
        None => Outcome::Error("unexpected response".into()),
    }
}

fn run_test(app: &App, p: &Plan) {
    let cl = &app.cl;
    let mut reason = "Finished".to_string();
    let mut low = 0u64;
    for_each_name(p, &mut |name: &str| {
        if out_of_range(name, p.rating) { low += 1; return true; }
        if cl.stop.load(SeqCst) { reason = "Stopped".into(); return false; }
        guard(&cl.st).stats.checked += 1;
        cl.add_log(name, "test");
        cl.wait(TEST_PACE);
        true
    });
    finish(app, format!("Test {}", reason.split(':').next().unwrap_or("").to_lowercase()), "idle");
    if low > 0 {
        cl.add_log(&format!("Skipped {} names not rated {}.", crate::scan::commas(low), range_text(p.rating.unwrap_or((0, 10)))), "info");
    }
    let checked = guard(&cl.st).stats.checked;
    cl.add_log(&format!("Test mode {}: {} name(s) generated. Nothing was checked.", reason.to_lowercase(), crate::scan::commas(checked)), "info");
    cl.running.store(false, SeqCst);
}

fn run(app: &App, p: &Plan, cookie: String, org: String, hooks: Vec<String>, hook_cfg: crate::webhook::HookCfg, hook_done: bool, ntfy_topic: Option<String>) {
    let cl = &app.cl;
    let agent: ureq::Agent = ureq::Agent::config_builder().tls_config(crate::accounts::tls()).http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(15))).build().into();
    let mut pacer = Pacer::new(p.dmin, p.dmax);
    let rfile = p.results_file.clone();
    let checked_path = app.store.paths.cl_checked.clone();
    let mut done_before = HashSet::new();
    if p.skip_known {
        if let Ok(t) = fs::read_to_string(&checked_path) { done_before.extend(t.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from)); }
        if let Ok(t) = fs::read_to_string(&rfile) { done_before.extend(t.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from)); }
    }
    let mut checked_f = fs::OpenOptions::new().create(true).append(true).open(&checked_path).ok();
    let (mut skipped, mut low_rated, mut n) = (0u64, 0u64, Stats::default());
    let mut reason = "Finished".to_string();
    let mut found_names: Vec<String> = vec![];

    for_each_name(p, &mut |name: &str| {
        if cl.stop.load(SeqCst) { reason = "Stopped".into(); return false; }
        if done_before.contains(name) { skipped += 1; return true; }
        if out_of_range(name, p.rating) { low_rated += 1; return true; }
        let outcome = loop {
            cl.wait(pacer.gap());
            cl.wait_while_paused();
            if cl.stop.load(SeqCst) { break None; }
            match check(&agent, name, &cookie, &org) {
                Outcome::Error(e) if e == "rate limited" => {
                    let wait = pacer.limited(3.0);
                    cl.add_log(&format!("Rate limited or blocked. Waiting {wait:.1}s..."), "warn");
                    cl.wait(wait);
                    continue;              // same name, tried again once the wait is over
                }
                Outcome::Error(e) if e.starts_with("session expired") => {
                    cl.add_log(&e, "err");
                    reason = "Stopped: session expired".into();
                    break None;
                }
                other => { pacer.eased(); break Some(other); }
            }
        };
        let Some(outcome) = outcome else {
            cl.stop.store(true, SeqCst);
            return false;
        };
        done_before.insert(name.to_string());
        match outcome {
            Outcome::Taken => {
                if let Some(f) = checked_f.as_mut() { let _ = writeln!(f, "{name}"); }
                n.taken += 1; n.checked += 1;
                let mut st = guard(&cl.st);
                st.stats.checked += 1; st.stats.taken += 1;
                drop(st);
                cl.add_log(&format!("{name}  taken"), "taken");
            }
            Outcome::Available => {
                let saved = fs::OpenOptions::new().create(true).append(true).open(&rfile).and_then(|mut f| writeln!(f, "{name}"));
                if let Err(e) = saved {
                    cl.add_log(&format!("Couldn't save '{name}' to {}: {e}", rfile.display()), "err");
                }
                if !hooks.is_empty() {
                    crate::webhook::announce(app, &hooks, &hook_cfg, name, n.available, n.checked);
                }
                if let Some(topic) = &ntfy_topic {
                    crate::ntfy::announce(app, topic, name, n.available + 1);
                }
                found_names.push(name.to_string());
                n.available += 1; n.checked += 1;
                let mut st = guard(&cl.st);
                st.stats.checked += 1; st.stats.available += 1;
                st.found.push(name.to_string());
                drop(st);
                cl.add_log(&format!("{name}  AVAILABLE"), "ok");
                if p.stop_after > 0 && n.available >= p.stop_after {
                    reason = format!("Done: found {} name(s)", n.available);
                    cl.stop.store(true, SeqCst);
                }
            }
            Outcome::Error(e) => {
                n.errors += 1; n.checked += 1;
                let mut st = guard(&cl.st);
                st.stats.checked += 1; st.stats.errors += 1;
                if st.error_names.len() < 5000 { st.error_names.push(name.to_string()); }
                drop(st);
                cl.add_log(&format!("{name}  error: {e}"), "err");
            }
        }
        if cl.stop.load(SeqCst) {
            if reason == "Finished" { reason = "Stopped".into(); }
            return false;
        }
        true
    });
    if skipped > 0 { cl.add_log(&format!("Skipped {} names checked in earlier runs.", crate::scan::commas(skipped)), "info"); }
    if low_rated > 0 { cl.add_log(&format!("Skipped {} names not rated {}.", crate::scan::commas(low_rated), range_text(p.rating.unwrap_or((0, 10)))), "info"); }
    if !hooks.is_empty() && hook_done {
        crate::webhook::summary(app, &hooks, hook_cfg.color, &reason, [n.checked, n.available, n.taken, n.errors], crate::scan::now_secs() - guard(&cl.st).start_time, &found_names);
    }
    finish(app, reason.split(':').next().unwrap_or("").to_string(), "idle");
    let found = guard(&cl.st).stats.available;
    cl.add_log(&format!("{reason}. {found} available handle(s) saved to {}", rfile.display()), "info");
    cl.running.store(false, SeqCst);
}

fn list_plan(app: &App, list: Vec<String>) -> Plan {
    Plan { lo: 2, hi: 30, tot_lo: 2, tot_hi: 30, words: Some(list), wmin: 1, wmax: 1, place: "any".into(),
           sequential: true, results_file: app.store.paths.cl_results.clone(), ..Default::default() }
}

fn start(app: &Shared, list: Option<Vec<String>>) -> Result<Value, PlanError> {
    let Ok(_one) = app.cl.starting.try_lock() else {
        return Err(plan_err("Already running", "A scan is already starting."));
    };
    if app.cl.running() {
        return Err(plan_err("Already running", "A scan is already running."));
    }
    let cfg = merged(app);
    let p = match list {
        Some(l) => list_plan(app, l),
        None => build_plan(app, &cfg)?,
    };
    let total = count_names(&p);
    let main_cfg = app.store.merged();
    let test_mode = b(&main_cfg, "test_mode");
    if test_mode {
        reset(app, "Test mode", total);
        app.cl.add_log(&format!("TEST MODE: generating handles, lengths {}-{}. Nothing is checked, and Claude isn't contacted.", p.tot_lo, p.tot_hi), "warn");
        app.cl.running.store(true, SeqCst);
        let a = app.clone();
        std::thread::spawn(move || run_test(&a, &p));
        return Ok(json!({"ok": true, "total": total, "test": true}));
    }
    let (cookie, org) = {
        let s = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
        (s.cl_cookie.clone(), s.cl_org.clone())
    };
    if cookie.is_empty() || org.is_empty() {
        return Err(plan_err("Not connected", "Paste your Claude session cookie and org id first (Account tab)."));
    }
    let hooks = if b(&cfg, "hook_on") {
        let urls = crate::webhook::cl_hooks(app);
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
    app.cl.add_log(&format!("Scan started: lengths {}-{}, charset '{}', delay {}-{}s", p.tot_lo, p.tot_hi, String::from_utf8_lossy(&p.chars), p.dmin, p.dmax), "info");
    app.cl.running.store(true, SeqCst);
    let a = app.clone();
    let hook_done = b(&cfg, "hook_done");
    std::thread::spawn(move || run(&a, &p, cookie, org, hooks, hook_cfg, hook_done, ntfy_topic));
    Ok(json!({"ok": true, "total": total}))
}

// ------------------------------------------------------------------ requests

/// The /api/cl* requests. None = not one of these paths.
pub fn handle(path: &str, body: &Map<String, Value>, app: &Shared) -> Option<Result<Value, PlanError>> {
    let cl = &app.cl;
    let ok = || Ok(json!({"ok": true}));
    Some(match path {
        "/api/cl/settings" => { patch(app, clean(body)); ok() }
        "/api/cl/connect" => (|| {
            let cookie = as_text(body.get("cookie").unwrap_or(&Value::Null)).trim().to_string();
            let org = as_text(body.get("org").unwrap_or(&Value::Null)).trim().to_string();
            if cookie.is_empty() || org.is_empty() {
                return Err(plan_err("Connect", "Paste both the cookie and the org id."));
            }
            let mut s = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
            s.cl_cookie = cookie.chars().take(4000).collect();
            s.cl_org = org.chars().take(100).collect();
            s.save(&app.store);
            ok()
        })(),
        "/api/cl/disconnect" => {
            let mut s = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
            s.cl_cookie.clear();
            s.cl_org.clear();
            s.save(&app.store);
            ok()
        }
        "/api/cl/connect/test" => (|| {
            let (cookie, org) = {
                let s = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
                (s.cl_cookie.clone(), s.cl_org.clone())
            };
            if cookie.is_empty() || org.is_empty() {
                return Err(plan_err("Claude account", "Paste your cookie and org id first."));
            }
            let agent: ureq::Agent = ureq::Agent::config_builder().tls_config(crate::accounts::tls())
                .http_status_as_error(false).timeout_global(Some(Duration::from_secs(10))).build().into();
            Ok(match check(&agent, "zzzlikelyfreezzz1", &cookie, &org) {
                Outcome::Error(e) if e.starts_with("session expired") => json!({"ok": false, "msg": e}),
                Outcome::Available | Outcome::Taken => json!({"ok": true, "msg": "Connected."}),
                Outcome::Error(e) => json!({"ok": false, "msg": format!("Couldn't confirm: {e}")}),
            })
        })(),
        "/api/cl/start" => (|| {
            if let Some(Value::Object(st)) = body.get("settings") {
                patch(app, clean(st));
            }
            let list = match body.get("names") {
                Some(v) if !v.is_null() => {
                    let (names, _) = crate::names::parse_name_list(&as_text(v));
                    let names: Vec<String> = names.into_iter()
                        .filter(|w| (2..=30).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')).collect();
                    if names.is_empty() {
                        return Err(plan_err("Check names", "No valid handles in the list (2-30 characters: a-z, 0-9, -)."));
                    }
                    Some(names)
                }
                _ if body.get("retry").map(truthy).unwrap_or(false) => {
                    let names: Vec<String> = guard(&cl.st).error_names.clone();
                    if names.is_empty() {
                        return Err(plan_err("Retry errors", "There are no names with errors to retry."));
                    }
                    Some(names)
                }
                _ => None,
            };
            start(app, list)
        })(),
        "/api/cl/stop" => {
            cl.stop.store(true, SeqCst);
            cl.pause.store(false, SeqCst);
            if cl.running() {
                let mut st = guard(&cl.st);
                (st.status, st.status_kind) = ("Stopping".into(), "warn".into());
            }
            ok()
        }
        "/api/cl/pause" => {
            if cl.running() {
                let now = !cl.pause.load(SeqCst);
                cl.pause.store(now, SeqCst);
                if now { cl.add_log("Paused", "warn") } else { cl.add_log("Resumed", "info") }
            }
            ok()
        }
        "/api/cl/clear_log" => { guard(&cl.st).log.clear(); ok() }
        "/api/cl/clear_found" => { guard(&cl.st).found.clear(); ok() }
        "/api/cl/forget_history" => { let _ = fs::remove_file(&app.store.paths.cl_checked); ok() }
        "/api/cl/webhook" => (|| {
            let mut urls: Vec<String> = vec![];
            for u in as_text(body.get("url").unwrap_or(&Value::Null)).split_whitespace() {
                if !urls.iter().any(|v| v == u) && urls.len() < 10 {
                    urls.push(u.into());
                }
            }
            crate::webhook::check_hooks(&urls)?;
            let mut s = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
            s.cl_hook = urls.join("\n");
            s.save(&app.store);
            ok()
        })(),
        "/api/cl/ntfy/test" => (|| {
            let topic = as_text(&merged(app)["ntfy_topic"]).trim().to_string();
            if topic.is_empty() {
                return Err(plan_err("Phone notifications", "Type a topic name first."));
            }
            if !crate::ntfy::valid_topic(&topic) {
                return Err(plan_err("Phone notifications", "Topic names can only have letters, numbers, - and _."));
            }
            Ok(crate::ntfy::test_send(&topic))
        })(),
        "/api/cl/webhook/test" => (|| {
            let urls = crate::webhook::cl_hooks(app);
            if urls.is_empty() {
                return Err(plan_err("Webhook", "Enter a webhook URL first."));
            }
            crate::webhook::check_hooks(&urls)?;
            let cfg = merged(app);
            Ok(crate::webhook::send_to(&urls, &crate::webhook::payload(&crate::webhook::hook_cfg(&cfg), &crate::webhook::hook_ctx("example-handle", 0, 0)), "Test message"))
        })(),
        _ => return None,
    })
}

pub fn settings(app: &App) -> Value {
    Value::Object(merged(app))
}

pub fn results(app: &App) -> Vec<String> {
    fs::read_to_string(&app.store.paths.cl_results).unwrap_or_default()
        .lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}
