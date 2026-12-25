//! Checking Roblox community (group) names: groups.roblox.com's own search/lookup endpoint, used by
//! Roblox's own site to look a group up by name, is public and needs no sign-in. It ranks an exact
//! (case-insensitive) name match first when one exists, so a name is taken if any returned group's name
//! matches exactly, available otherwise. Runs as its own independent scan, separate from the other apps.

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

const CHECK_URL: &str = "https://groups.roblox.com/v1/groups/search/lookup?groupName=";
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

// ------------------------------------------------------------------ settings (kept under "rc" in the same file)

fn defaults() -> Map<String, Value> {
    match json!({
        "min": "3", "max": "50", "dmin": "1", "dmax": "3", "letters": true, "digits": false, "underscore": false,
        "mode": "random", "skip_known": true, "stop_after": "0", "min_rating": "0", "max_rating": "10",
        "hook_on": false, "hook_done": false, "ntfy_on": false, "ntfy_topic": "",
    }) {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

pub fn merged(app: &App) -> Map<String, Value> {
    let d = app.store.load().get("rc").and_then(Value::as_object).cloned().unwrap_or_default();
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
    let mut rc = app.store.load().get("rc").and_then(Value::as_object).cloned().unwrap_or_default();
    rc.extend(changes);
    let mut m = Map::new();
    m.insert("rc".into(), Value::Object(rc));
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

pub struct RobloxCommunity {
    st: Mutex<State>,
    stop: AtomicBool,
    pause: AtomicBool,
    running: AtomicBool,
    starting: Mutex<()>,
}

impl Default for RobloxCommunity {
    fn default() -> RobloxCommunity {
        RobloxCommunity {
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

impl RobloxCommunity {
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
    let rc = &app.rc;
    let st = guard(&rc.st);
    let running = rc.running();
    let paused = rc.pause.load(SeqCst);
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
/// "what kind of names" settings used by every app. 3-50 characters is Roblox's own community name limit.
fn build_plan(app: &App, cfg: &Map<String, Value>) -> Result<Plan, PlanError> {
    let bad = || plan_err("Invalid input", "Lengths and 'stop after' must be numbers.");
    let lo: i64 = s(cfg, "min").trim().parse().map_err(|_| bad())?;
    let hi: i64 = s(cfg, "max").trim().parse().map_err(|_| bad())?;
    if lo < 3 || hi > 50 || lo > hi {
        return Err(plan_err("Invalid length", "Lengths must satisfy 3 <= min <= max <= 50 (Roblox's community name limit)."));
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
            return Err(plan_err("Must contain", "That text uses a character type you haven't turned on above."));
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
            return Err(plan_err("Nothing to search", "None of those words match the character types you've turned on."));
        }
    }
    let mut p = Plan { lo, hi, tot_lo: lo, tot_hi: hi, chars, place, words, wmin, wmax, must,
                       sequential: s(cfg, "mode") == "shortest" && !build_on, skip_known: b(cfg, "skip_known"),
                       dmin, dmax, delay: (dmin + dmax) / 2.0, stop_after: stop_after as u64,
                       results_file: app.store.paths.rc_results.clone(), ..Default::default() };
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
    let mut st = guard(&app.rc.st);
    app.rc.stop.store(false, SeqCst);
    app.rc.pause.store(false, SeqCst);
    st.error_names.clear();
    st.stats = Stats::default();
    st.total = total;
    st.start_time = crate::scan::now_secs();
    st.status = status.into();
    st.status_kind = "run".into();
}

fn finish(app: &App, status: String, kind: &str) {
    let mut st = guard(&app.rc.st);
    st.status = status;
    st.status_kind = kind.into();
}

enum Outcome {
    Available,
    Taken,
    Error(String),
}

// GET /v1/groups/search/lookup?groupName=NAME: Roblox's own group-search-by-name endpoint, which ranks
// an exact (case-insensitive) name match first whenever one exists. If any returned group's name matches
// the query exactly, the name is taken; an empty or non-matching result means it's free.
fn check(agent: &ureq::Agent, name: &str) -> Outcome {
    let url = format!("{CHECK_URL}{name}");
    let mut r = match agent.get(&url).header("User-Agent", USER_AGENT).call() {
        Ok(r) => r,
        Err(e) => return Outcome::Error(format!("network error: {e}")),
    };
    let status = r.status().as_u16();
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
        return Outcome::Error("rate limited".into());
    };
    let Some(data) = v.get("data").and_then(Value::as_array) else {
        return Outcome::Error("unexpected response".into());
    };
    let taken = data.iter().any(|g| g.get("name").and_then(Value::as_str).is_some_and(|n| n.eq_ignore_ascii_case(name)));
    if taken { Outcome::Taken } else { Outcome::Available }
}

fn run_test(app: &App, p: &Plan) {
    let rc = &app.rc;
    let mut reason = "Finished".to_string();
    let mut low = 0u64;
    for_each_name(p, &mut |name: &str| {
        if out_of_range(name, p.rating) { low += 1; return true; }
        if rc.stop.load(SeqCst) { reason = "Stopped".into(); return false; }
        guard(&rc.st).stats.checked += 1;
        rc.add_log(name, "test");
        rc.wait(TEST_PACE);
        true
    });
    finish(app, format!("Test {}", reason.split(':').next().unwrap_or("").to_lowercase()), "idle");
    if low > 0 {
        rc.add_log(&format!("Skipped {} names not rated {}.", crate::scan::commas(low), range_text(p.rating.unwrap_or((0, 10)))), "info");
    }
    let checked = guard(&rc.st).stats.checked;
    rc.add_log(&format!("Test mode {}: {} name(s) generated. Nothing was checked.", reason.to_lowercase(), crate::scan::commas(checked)), "info");
    rc.running.store(false, SeqCst);
}

fn run(app: &App, p: &Plan, hooks: Vec<String>, hook_cfg: crate::webhook::HookCfg, hook_done: bool, ntfy_topic: Option<String>) {
    let rc = &app.rc;
    let agent: ureq::Agent = ureq::Agent::config_builder().tls_config(crate::accounts::tls()).http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(15))).build().into();
    let mut pacer = Pacer::new(p.dmin, p.dmax);
    let rfile = p.results_file.clone();
    let checked_path = app.store.paths.rc_checked.clone();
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
        if rc.stop.load(SeqCst) { reason = "Stopped".into(); return false; }
        if done_before.contains(name) { skipped += 1; return true; }
        if out_of_range(name, p.rating) { low_rated += 1; return true; }
        let outcome = loop {
            rc.wait(pacer.gap());
            rc.wait_while_paused();
            if rc.stop.load(SeqCst) { break None; }
            match check(&agent, name) {
                Outcome::Error(e) if e == "rate limited" => {
                    let wait = pacer.limited(3.0);
                    rc.add_log(&format!("Rate limited. Waiting {wait:.1}s..."), "warn");
                    rc.wait(wait);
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
                let mut st = guard(&rc.st);
                st.stats.checked += 1; st.stats.taken += 1;
                drop(st);
                rc.add_log(&format!("{name}  taken"), "taken");
            }
            Outcome::Available => {
                let saved = fs::OpenOptions::new().create(true).append(true).open(&rfile).and_then(|mut f| writeln!(f, "{name}"));
                if let Err(e) = saved {
                    rc.add_log(&format!("Couldn't save '{name}' to {}: {e}", rfile.display()), "err");
                }
                if !hooks.is_empty() {
                    crate::webhook::announce(app, &hooks, &hook_cfg, name, n.available, n.checked);
                }
                if let Some(topic) = &ntfy_topic {
                    crate::ntfy::announce(app, topic, name, n.available + 1);
                }
                found_names.push(name.to_string());
                n.available += 1; n.checked += 1;
                let mut st = guard(&rc.st);
                st.stats.checked += 1; st.stats.available += 1;
                st.found.push(name.to_string());
                drop(st);
                rc.add_log(&format!("{name}  AVAILABLE"), "ok");
                if p.stop_after > 0 && n.available >= p.stop_after {
                    reason = format!("Done: found {} name(s)", n.available);
                    rc.stop.store(true, SeqCst);
                }
            }
            Outcome::Error(e) => {
                n.errors += 1; n.checked += 1;
                let mut st = guard(&rc.st);
                st.stats.checked += 1; st.stats.errors += 1;
                if st.error_names.len() < 5000 { st.error_names.push(name.to_string()); }
                drop(st);
                rc.add_log(&format!("{name}  error: {e}"), "err");
            }
        }
        if rc.stop.load(SeqCst) {
            if reason == "Finished" { reason = "Stopped".into(); }
            return false;
        }
        true
    });
    if skipped > 0 { rc.add_log(&format!("Skipped {} names checked in earlier runs.", crate::scan::commas(skipped)), "info"); }
    if low_rated > 0 { rc.add_log(&format!("Skipped {} names not rated {}.", crate::scan::commas(low_rated), range_text(p.rating.unwrap_or((0, 10)))), "info"); }
    if !hooks.is_empty() && hook_done {
        crate::webhook::summary(app, &hooks, hook_cfg.color, &reason, [n.checked, n.available, n.taken, n.errors], crate::scan::now_secs() - guard(&rc.st).start_time, &found_names);
    }
    finish(app, reason.split(':').next().unwrap_or("").to_string(), "idle");
    let found = guard(&rc.st).stats.available;
    rc.add_log(&format!("{reason}. {found} available name(s) saved to {}", rfile.display()), "info");
    rc.running.store(false, SeqCst);
}

fn list_plan(app: &App, list: Vec<String>) -> Plan {
    Plan { lo: 3, hi: 50, tot_lo: 3, tot_hi: 50, words: Some(list), wmin: 1, wmax: 1, place: "any".into(),
           sequential: true, results_file: app.store.paths.rc_results.clone(), ..Default::default() }
}

fn start(app: &Shared, list: Option<Vec<String>>) -> Result<Value, PlanError> {
    let Ok(_one) = app.rc.starting.try_lock() else {
        return Err(plan_err("Already running", "A scan is already starting."));
    };
    if app.rc.running() {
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
        app.rc.add_log(&format!("TEST MODE: generating names, lengths {}-{}. Nothing is checked, and Roblox isn't contacted.", p.tot_lo, p.tot_hi), "warn");
        app.rc.running.store(true, SeqCst);
        let a = app.clone();
        std::thread::spawn(move || run_test(&a, &p));
        return Ok(json!({"ok": true, "total": total, "test": true}));
    }
    let hooks = if b(&cfg, "hook_on") {
        let urls = crate::webhook::rc_hooks(app);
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
    app.rc.add_log(&format!("Scan started: lengths {}-{}, charset '{}', delay {}-{}s", p.tot_lo, p.tot_hi, String::from_utf8_lossy(&p.chars), p.dmin, p.dmax), "info");
    app.rc.running.store(true, SeqCst);
    let a = app.clone();
    let hook_done = b(&cfg, "hook_done");
    std::thread::spawn(move || run(&a, &p, hooks, hook_cfg, hook_done, ntfy_topic));
    Ok(json!({"ok": true, "total": total}))
}

// ------------------------------------------------------------------ requests

/// The /api/rc* requests. None = not one of these paths.
pub fn handle(path: &str, body: &Map<String, Value>, app: &Shared) -> Option<Result<Value, PlanError>> {
    let rc = &app.rc;
    let ok = || Ok(json!({"ok": true}));
    Some(match path {
        "/api/rc/settings" => { patch(app, clean(body)); ok() }
        "/api/rc/start" => (|| {
            if let Some(Value::Object(st)) = body.get("settings") {
                patch(app, clean(st));
            }
            let list = match body.get("names") {
                Some(v) if !v.is_null() => {
                    let (names, _) = crate::names::parse_name_list(&as_text(v));
                    let names: Vec<String> = names.into_iter()
                        .filter(|w| (3..=50).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')).collect();
                    if names.is_empty() {
                        return Err(plan_err("Check names", "No valid community names in the list (3-50 characters: a-z, 0-9, _)."));
                    }
                    Some(names)
                }
                _ if body.get("retry").map(truthy).unwrap_or(false) => {
                    let names: Vec<String> = guard(&rc.st).error_names.clone();
                    if names.is_empty() {
                        return Err(plan_err("Retry errors", "There are no names with errors to retry."));
                    }
                    Some(names)
                }
                _ => None,
            };
            start(app, list)
        })(),
        "/api/rc/stop" => {
            rc.stop.store(true, SeqCst);
            rc.pause.store(false, SeqCst);
            if rc.running() {
                let mut st = guard(&rc.st);
                (st.status, st.status_kind) = ("Stopping".into(), "warn".into());
            }
            ok()
        }
        "/api/rc/pause" => {
            if rc.running() {
                let now = !rc.pause.load(SeqCst);
                rc.pause.store(now, SeqCst);
                if now { rc.add_log("Paused", "warn") } else { rc.add_log("Resumed", "info") }
            }
            ok()
        }
        "/api/rc/clear_log" => { guard(&rc.st).log.clear(); ok() }
        "/api/rc/clear_found" => { guard(&rc.st).found.clear(); ok() }
        "/api/rc/forget_history" => { let _ = fs::remove_file(&app.store.paths.rc_checked); ok() }
        "/api/rc/webhook" => (|| {
            let mut urls: Vec<String> = vec![];
            for u in as_text(body.get("url").unwrap_or(&Value::Null)).split_whitespace() {
                if !urls.iter().any(|v| v == u) && urls.len() < 10 {
                    urls.push(u.into());
                }
            }
            crate::webhook::check_hooks(&urls)?;
            let mut s = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
            s.rc_hook = urls.join("\n");
            s.save(&app.store);
            ok()
        })(),
        "/api/rc/ntfy/test" => (|| {
            let topic = as_text(&merged(app)["ntfy_topic"]).trim().to_string();
            if topic.is_empty() {
                return Err(plan_err("Phone notifications", "Type a topic name first."));
            }
            if !crate::ntfy::valid_topic(&topic) {
                return Err(plan_err("Phone notifications", "Topic names can only have letters, numbers, - and _."));
            }
            Ok(crate::ntfy::test_send(&topic))
        })(),
        "/api/rc/webhook/test" => (|| {
            let urls = crate::webhook::rc_hooks(app);
            if urls.is_empty() {
                return Err(plan_err("Webhook", "Enter a webhook URL first."));
            }
            crate::webhook::check_hooks(&urls)?;
            let cfg = merged(app);
            Ok(crate::webhook::send_to(&urls, &crate::webhook::payload(&crate::webhook::hook_cfg(&cfg), &crate::webhook::hook_ctx("example_community", 0, 0)), "Test message"))
        })(),
        _ => return None,
    })
}

pub fn settings(app: &App) -> Value {
    Value::Object(merged(app))
}

pub fn results(app: &App) -> Vec<String> {
    fs::read_to_string(&app.store.paths.rc_results).unwrap_or_default()
        .lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}
