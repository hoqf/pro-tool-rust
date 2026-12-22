//! Checking Riot IDs (the "name#tag" pair every Riot account now has, across League, Valorant, etc).
//! Unlike TikTok, Riot has an official endpoint for this - GET /riot/account/v1/accounts/by-riot-id/
//! {gameName}/{tagLine} - so this needs a personal or production API key from the Riot Developer
//! Portal (developer.riotgames.com), entered on the Webhook tab. 200 means the Riot ID exists (taken),
//! 404 means it doesn't (available). The tag is either typed in (checking many names under one tag)
//! or picked once at random for the run if left blank; pasting a list only checks game names (plain
//! text), each combined with that same run's tag. Runs as its own independent scan.

use crate::names::{count_names, for_each_name, out_of_range, range_text, Plan};
use crate::server::{plan_err, App, PlanError, Shared};
use crate::settings::{as_text, truthy};
use rand::seq::IndexedRandom;
use rand::Rng;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

const REGIONS: &[&str] = &["americas", "europe", "asia"];
const MAX_DELAY: f64 = 600.0;
const LOG_MAX: usize = 3000;
const TEST_PACE: f64 = 0.1;

fn s<'a>(cfg: &'a Map<String, Value>, k: &str) -> &'a str {
    cfg.get(k).and_then(Value::as_str).unwrap_or("")
}

fn b(cfg: &Map<String, Value>, k: &str) -> bool {
    cfg.get(k).map(truthy).unwrap_or(false)
}

fn is_tag(t: &str) -> bool {
    (3..=5).contains(&t.len()) && t.bytes().all(|c| c.is_ascii_alphanumeric())
}

pub fn random_tag() -> String {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::rng();
    let n = rng.random_range(3..=5);
    (0..n).map(|_| *CHARS.choose(&mut rng).unwrap_or(&b'a') as char).collect()
}

// ------------------------------------------------------------------ settings (kept under "riot" in the same file)

fn defaults() -> Map<String, Value> {
    match json!({
        "min": "3", "max": "16", "dmin": "1.2", "dmax": "3", "letters": true, "digits": true,
        "tag": "", "region": "americas",
        "mode": "random", "skip_known": true, "stop_after": "0", "min_rating": "0", "max_rating": "10",
        "hook_on": false, "hook_done": false, "ntfy_on": false, "ntfy_topic": "",
    }) {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

pub fn merged(app: &App) -> Map<String, Value> {
    let d = app.store.load().get("riot").and_then(Value::as_object).cloned().unwrap_or_default();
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
    if !REGIONS.contains(&out["region"].as_str().unwrap_or("")) {
        out.insert("region".into(), json!("americas"));
    }
    out
}

fn clean(body: &Map<String, Value>) -> Map<String, Value> {
    let defs = defaults();
    let mut out = Map::new();
    for (k, def) in &defs {
        let Some(v) = body.get(k) else { continue };
        match def {
            Value::String(_) if k != "mode" && k != "region" => {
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
    if let Some(Value::String(r)) = body.get("region") {
        if REGIONS.contains(&r.as_str()) {
            out.insert("region".into(), Value::String(r.clone()));
        }
    }
    out
}

fn patch(app: &App, changes: Map<String, Value>) {
    let mut rt = app.store.load().get("riot").and_then(Value::as_object).cloned().unwrap_or_default();
    rt.extend(changes);
    let mut m = Map::new();
    m.insert("riot".into(), Value::Object(rt));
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

pub struct Riot {
    st: Mutex<State>,
    stop: AtomicBool,
    pause: AtomicBool,
    running: AtomicBool,
    starting: Mutex<()>,
}

impl Default for Riot {
    fn default() -> Riot {
        Riot {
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

impl Riot {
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
    let rt = &app.riot;
    let st = guard(&rt.st);
    let running = rt.running();
    let paused = rt.pause.load(SeqCst);
    let elapsed = if st.start_time > 0.0 { crate::scan::now_secs() - st.start_time } else { 0.0 };
    let status = if paused && running { "Paused".to_string() } else { st.status.clone() };
    let log: Vec<&Value> = st.log.iter().filter(|e| e["id"].as_u64().unwrap_or(0) > since).collect();
    json!({"running": running, "paused": paused, "status": status, "status_kind": st.status_kind, "stats": st.stats.json(),
           "total": st.total, "elapsed": elapsed, "found": &st.found[st.found.len().saturating_sub(500)..],
           "errors_pending": st.error_names.len(),
           "log": &log[log.len().saturating_sub(600)..], "seq": st.seq})
}

// ------------------------------------------------------------------ plan (game name only - the tag is resolved once per run, see start())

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

/// Game name (3-16 alphanumeric, Riot's own limit). Must contain / Real words / Word builder are
/// shared with Discord - the same "what kind of names" settings used by every app - but since those
/// can produce underscores and periods (not valid in a Riot game name), both the typed "must contain"
/// text and anything Real words / Word builder generate are filtered down to letters/digits only.
fn build_plan(app: &App, cfg: &Map<String, Value>) -> Result<Plan, PlanError> {
    let bad = || plan_err("Invalid input", "Lengths and 'stop after' must be numbers.");
    let lo: i64 = s(cfg, "min").trim().parse().map_err(|_| bad())?;
    let hi: i64 = s(cfg, "max").trim().parse().map_err(|_| bad())?;
    if lo < 3 || hi > 16 || lo > hi {
        return Err(plan_err("Invalid length", "Lengths must satisfy 3 <= min <= max <= 16 (Riot's game name limit)."));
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
            return Err(plan_err("Must contain", "Riot game names are letters and digits only - '_' and '.' can't be used here."));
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
            return Err(plan_err("Nothing to search", "None of those words are letters/digits only, which is all a Riot game name can use."));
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

/// The tag to use for this run: a typed tag (3-5 alphanumeric), or one picked at random if left blank.
fn resolve_tag(cfg: &Map<String, Value>) -> Result<String, PlanError> {
    let typed = s(cfg, "tag").trim().to_string();
    if typed.is_empty() {
        return Ok(random_tag());
    }
    if !is_tag(&typed) {
        return Err(plan_err("Invalid tag", "A Riot tag is 3-5 letters/digits, or leave it blank for a random one."));
    }
    Ok(typed.to_lowercase())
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
    let mut st = guard(&app.riot.st);
    app.riot.stop.store(false, SeqCst);
    app.riot.pause.store(false, SeqCst);
    st.error_names.clear();
    st.stats = Stats::default();
    st.total = total;
    st.start_time = crate::scan::now_secs();
    st.status = status.into();
    st.status_kind = "run".into();
}

fn finish(app: &App, status: String, kind: &str) {
    let mut st = guard(&app.riot.st);
    st.status = status;
    st.status_kind = kind.into();
}

enum Outcome {
    Available,
    Taken,
    InvalidKey,
    Error(String),
}

/// GET /riot/account/v1/accounts/by-riot-id/{name}/{tag}: 200 = exists (taken), 404 = not found
/// (available), 429 = rate limited (back off and retry), 401/403 = the API key is bad or expired
/// (nothing further will work, so the whole scan stops rather than burning through every name as
/// an error). Anything else is logged and counted as an error for that one name.
fn check(agent: &ureq::Agent, key: &str, region: &str, name: &str, tag: &str) -> Outcome {
    let url = format!("https://{region}.api.riotgames.com/riot/account/v1/accounts/by-riot-id/{name}/{tag}");
    match agent.get(&url).header("X-Riot-Token", key).call() {
        Ok(r) => match r.status().as_u16() {
            200 => Outcome::Taken,
            404 => Outcome::Available,
            429 => Outcome::Error("rate limited".into()),
            401 | 403 => Outcome::InvalidKey,
            code => Outcome::Error(format!("bad response (HTTP {code})")),
        },
        Err(e) => Outcome::Error(format!("network error: {e}")),
    }
}

fn run_test(app: &App, p: &Plan, tag: &str) {
    let rt = &app.riot;
    let mut reason = "Finished".to_string();
    let mut low = 0u64;
    for_each_name(p, &mut |name: &str| {
        if out_of_range(name, p.rating) { low += 1; return true; }
        if rt.stop.load(SeqCst) { reason = "Stopped".into(); return false; }
        guard(&rt.st).stats.checked += 1;
        rt.add_log(&format!("{name}#{tag}"), "test");
        rt.wait(TEST_PACE);
        true
    });
    finish(app, format!("Test {}", reason.split(':').next().unwrap_or("").to_lowercase()), "idle");
    if low > 0 {
        rt.add_log(&format!("Skipped {} names not rated {}.", crate::scan::commas(low), range_text(p.rating.unwrap_or((0, 10)))), "info");
    }
    let checked = guard(&rt.st).stats.checked;
    rt.add_log(&format!("Test mode {}: {} name(s) generated. Nothing was checked.", reason.to_lowercase(), crate::scan::commas(checked)), "info");
    rt.running.store(false, SeqCst);
}

#[allow(clippy::too_many_arguments)]
fn run(app: &App, p: &Plan, key: String, region: String, tag: String, hooks: Vec<String>, hook_cfg: crate::webhook::HookCfg, hook_done: bool, ntfy_topic: Option<String>) {
    let rt = &app.riot;
    let agent: ureq::Agent = ureq::Agent::config_builder().tls_config(crate::accounts::tls()).http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(15))).build().into();
    let mut pacer = Pacer::new(p.dmin, p.dmax);
    let rfile = p.results_file.clone();
    let checked_path = app.store.paths.rt_checked.clone();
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
        let full_id = format!("{name}#{tag}");
        if rt.stop.load(SeqCst) { reason = "Stopped".into(); return false; }
        if done_before.contains(&full_id) { skipped += 1; return true; }
        if out_of_range(name, p.rating) { low_rated += 1; return true; }
        let outcome = loop {
            rt.wait(pacer.gap());
            rt.wait_while_paused();
            if rt.stop.load(SeqCst) { break None; }
            match check(&agent, &key, &region, name, &tag) {
                Outcome::Error(e) if e == "rate limited" => {
                    let wait = pacer.limited(3.0);
                    rt.add_log(&format!("Rate limited. Waiting {wait:.1}s..."), "warn");
                    rt.wait(wait);
                    continue;              // same name, tried again once the wait is over
                }
                other => { pacer.eased(); break Some(other); }
            }
        };
        let Some(outcome) = outcome else {
            reason = "Stopped".into();
            return false;
        };
        match outcome {
            Outcome::InvalidKey => {
                rt.add_log("Riot API key is invalid or expired. Update it on the Webhook tab and start again.", "err");
                reason = "Stopped: invalid API key".into();
                rt.stop.store(true, SeqCst);
                return false;
            }
            Outcome::Taken => {
                done_before.insert(full_id.clone());
                if let Some(f) = checked_f.as_mut() { let _ = writeln!(f, "{full_id}"); }
                n.taken += 1; n.checked += 1;
                let mut st = guard(&rt.st);
                st.stats.checked += 1; st.stats.taken += 1;
                drop(st);
                rt.add_log(&format!("{full_id}  taken"), "taken");
            }
            Outcome::Available => {
                done_before.insert(full_id.clone());
                let saved = fs::OpenOptions::new().create(true).append(true).open(&rfile).and_then(|mut f| writeln!(f, "{full_id}"));
                if let Err(e) = saved {
                    rt.add_log(&format!("Couldn't save '{full_id}' to {}: {e}", rfile.display()), "err");
                }
                if !hooks.is_empty() {
                    crate::webhook::announce(app, &hooks, &hook_cfg, &full_id, n.available, n.checked);
                }
                if let Some(topic) = &ntfy_topic {
                    crate::ntfy::announce(app, topic, &full_id, n.available + 1);
                }
                found_names.push(full_id.clone());
                n.available += 1; n.checked += 1;
                let mut st = guard(&rt.st);
                st.stats.checked += 1; st.stats.available += 1;
                st.found.push(full_id.clone());
                drop(st);
                rt.add_log(&format!("{full_id}  AVAILABLE"), "ok");
                if p.stop_after > 0 && n.available >= p.stop_after {
                    reason = format!("Done: found {} name(s)", n.available);
                    rt.stop.store(true, SeqCst);
                }
            }
            Outcome::Error(e) => {
                n.errors += 1; n.checked += 1;
                let mut st = guard(&rt.st);
                st.stats.checked += 1; st.stats.errors += 1;
                if st.error_names.len() < 5000 { st.error_names.push(name.to_string()); }
                drop(st);
                rt.add_log(&format!("{full_id}  error: {e}"), "err");
            }
        }
        if rt.stop.load(SeqCst) {
            if reason == "Finished" { reason = "Stopped".into(); }
            return false;
        }
        true
    });
    if skipped > 0 { rt.add_log(&format!("Skipped {} names checked in earlier runs.", crate::scan::commas(skipped)), "info"); }
    if low_rated > 0 { rt.add_log(&format!("Skipped {} names not rated {}.", crate::scan::commas(low_rated), range_text(p.rating.unwrap_or((0, 10)))), "info"); }
    if !hooks.is_empty() && hook_done {
        crate::webhook::summary(app, &hooks, hook_cfg.color, &reason, [n.checked, n.available, n.taken, n.errors], crate::scan::now_secs() - guard(&rt.st).start_time, &found_names);
    }
    finish(app, reason.split(':').next().unwrap_or("").to_string(), "idle");
    let found = guard(&rt.st).stats.available;
    rt.add_log(&format!("{reason}. {found} available Riot ID(s) saved to {}", rfile.display()), "info");
    rt.running.store(false, SeqCst);
}

/// A pasted list: game names only (plain text, 3-16 letters/digits) - each is combined with the
/// run's own tag, same as a generated name. Paste "name#tag" directly isn't supported here.
fn list_plan(list: Vec<String>) -> Plan {
    let list: Vec<String> = list.into_iter()
        .filter(|w| (3..=16).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_alphanumeric())).collect();
    Plan { lo: 3, hi: 16, tot_lo: 3, tot_hi: 16, words: Some(list), wmin: 1, wmax: 1, place: "any".into(),
           sequential: true, ..Default::default() }
}

fn start(app: &Shared, list: Option<Vec<String>>) -> Result<Value, PlanError> {
    let Ok(_one) = app.riot.starting.try_lock() else {
        return Err(plan_err("Already running", "A scan is already starting."));
    };
    if app.riot.running() {
        return Err(plan_err("Already running", "A scan is already running."));
    }
    let cfg = merged(app);
    let tag = resolve_tag(&cfg)?;
    let region = s(&cfg, "region").to_string();
    let mut p = match list {
        Some(l) => list_plan(l),
        None => build_plan(app, &cfg)?,
    };
    p.results_file = app.store.paths.rt_results.clone();
    let total = count_names(&p);
    let main_cfg = app.store.merged();
    let test_mode = b(&main_cfg, "test_mode");
    if test_mode {
        reset(app, "Test mode", total);
        app.riot.add_log(&format!("TEST MODE: generating names, lengths {}-{}, tag '{tag}'. Nothing is checked, and Riot isn't contacted.", p.tot_lo, p.tot_hi), "warn");
        app.riot.running.store(true, SeqCst);
        let a = app.clone();
        std::thread::spawn(move || run_test(&a, &p, &tag));
        return Ok(json!({"ok": true, "total": total, "test": true}));
    }
    let key = app.secrets.lock().unwrap_or_else(|e| e.into_inner()).riot_key.clone();
    if key.is_empty() {
        return Err(plan_err("Riot API key", "Enter your Riot API key first (Webhook tab). Get a free personal key from developer.riotgames.com."));
    }
    let hooks = if b(&cfg, "hook_on") {
        let urls = crate::webhook::rt_hooks(app);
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
    app.riot.add_log(&format!("Scan started: lengths {}-{}, charset '{}', tag '{tag}', region {region}, delay {}-{}s", p.tot_lo, p.tot_hi, String::from_utf8_lossy(&p.chars), p.dmin, p.dmax), "info");
    app.riot.running.store(true, SeqCst);
    let a = app.clone();
    let hook_done = b(&cfg, "hook_done");
    std::thread::spawn(move || run(&a, &p, key, region, tag, hooks, hook_cfg, hook_done, ntfy_topic));
    Ok(json!({"ok": true, "total": total}))
}

// ------------------------------------------------------------------ requests

/// The /api/riot* requests. None = not one of these paths.
pub fn handle(path: &str, body: &Map<String, Value>, app: &Shared) -> Option<Result<Value, PlanError>> {
    let rt = &app.riot;
    let ok = || Ok(json!({"ok": true}));
    Some(match path {
        "/api/riot/settings" => { patch(app, clean(body)); ok() }
        "/api/riot/start" => (|| {
            if let Some(Value::Object(st)) = body.get("settings") {
                patch(app, clean(st));
            }
            let list = match body.get("names") {
                Some(v) if !v.is_null() => {
                    let (names, _) = crate::names::parse_name_list(&as_text(v));
                    let names: Vec<String> = names.into_iter()
                        .filter(|w| (3..=16).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_alphanumeric())).collect();
                    if names.is_empty() {
                        return Err(plan_err("Check names", "No valid game names in the list (3-16 letters/digits each)."));
                    }
                    Some(names)
                }
                _ if body.get("retry").map(truthy).unwrap_or(false) => {
                    let names: Vec<String> = guard(&rt.st).error_names.clone();
                    if names.is_empty() {
                        return Err(plan_err("Retry errors", "There are no names with errors to retry."));
                    }
                    Some(names)
                }
                _ => None,
            };
            start(app, list)
        })(),
        "/api/riot/stop" => {
            rt.stop.store(true, SeqCst);
            rt.pause.store(false, SeqCst);
            if rt.running() {
                let mut st = guard(&rt.st);
                (st.status, st.status_kind) = ("Stopping".into(), "warn".into());
            }
            ok()
        }
        "/api/riot/pause" => {
            if rt.running() {
                let now = !rt.pause.load(SeqCst);
                rt.pause.store(now, SeqCst);
                if now { rt.add_log("Paused", "warn") } else { rt.add_log("Resumed", "info") }
            }
            ok()
        }
        "/api/riot/clear_log" => { guard(&rt.st).log.clear(); ok() }
        "/api/riot/clear_found" => { guard(&rt.st).found.clear(); ok() }
        "/api/riot/forget_history" => { let _ = fs::remove_file(&app.store.paths.rt_checked); ok() }
        "/api/riot/key" => (|| {
            let key = as_text(body.get("key").unwrap_or(&Value::Null)).trim().to_string();
            if key.len() < 10 || key.len() > 120 || !key.bytes().all(|b| b.is_ascii_graphic()) {
                return Err(plan_err("Riot API key", "That doesn't look like a Riot API key."));
            }
            let mut s = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
            s.riot_key = key;
            s.save(&app.store);
            ok()
        })(),
        "/api/riot/key/test" => (|| {
            let key = app.secrets.lock().unwrap_or_else(|e| e.into_inner()).riot_key.clone();
            if key.is_empty() {
                return Err(plan_err("Riot API key", "Enter a Riot API key first."));
            }
            let region = s(&merged(app), "region").to_string();
            let agent: ureq::Agent = ureq::Agent::config_builder().tls_config(crate::accounts::tls())
                .http_status_as_error(false).timeout_global(Some(Duration::from_secs(10))).build().into();
            Ok(match check(&agent, &key, &region, "zzzlikelyfreezzz", "zzz") {
                Outcome::InvalidKey => json!({"ok": false, "msg": "Riot rejected that key (invalid or expired)."}),
                Outcome::Available | Outcome::Taken => json!({"ok": true, "msg": "Key works."}),
                Outcome::Error(e) => json!({"ok": false, "msg": format!("Couldn't confirm: {e}")}),
            })
        })(),
        "/api/riot/webhook" => (|| {
            let mut urls: Vec<String> = vec![];
            for u in as_text(body.get("url").unwrap_or(&Value::Null)).split_whitespace() {
                if !urls.iter().any(|x| x == u) && urls.len() < 10 {
                    urls.push(u.into());
                }
            }
            crate::webhook::check_hooks(&urls)?;
            let mut s = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
            s.rt_hook = urls.join("\n");
            s.save(&app.store);
            ok()
        })(),
        "/api/riot/ntfy/test" => (|| {
            let topic = as_text(&merged(app)["ntfy_topic"]).trim().to_string();
            if topic.is_empty() {
                return Err(plan_err("Phone notifications", "Type a topic name first."));
            }
            if !crate::ntfy::valid_topic(&topic) {
                return Err(plan_err("Phone notifications", "Topic names can only have letters, numbers, - and _."));
            }
            Ok(crate::ntfy::test_send(&topic))
        })(),
        "/api/riot/webhook/test" => (|| {
            let urls = crate::webhook::rt_hooks(app);
            if urls.is_empty() {
                return Err(plan_err("Webhook", "Enter a webhook URL first."));
            }
            crate::webhook::check_hooks(&urls)?;
            let cfg = merged(app);
            Ok(crate::webhook::send_to(&urls, &crate::webhook::payload(&crate::webhook::hook_cfg(&cfg), &crate::webhook::hook_ctx("example#tag", 0, 0)), "Test message"))
        })(),
        _ => return None,
    })
}

pub fn settings(app: &App) -> Value {
    Value::Object(merged(app))
}

pub fn results(app: &App) -> Vec<String> {
    fs::read_to_string(&app.store.paths.rt_results).unwrap_or_default()
        .lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}
