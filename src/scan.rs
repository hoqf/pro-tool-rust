//! Scanning: turning the Search settings into a plan, word lists, and the scan itself.

use crate::accounts::token_problem;
use crate::names::{self, count_names, for_each_name, fold_text, out_of_range, range_text, Plan, MAX_WORDS};
use crate::server::{plan_err, App, PlanError, Shared};
use crate::settings::{as_text, truthy, Store};
use rand::Rng;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const CHECK_URL: &str = "https://discord.com/api/v9/users/@me/pomelo-attempt";
const DICT_URL: &str = "https://raw.githubusercontent.com/wooorm/dictionaries/main/dictionaries/{code}/index.dic";
const DESCRIBE_URL: &str = "https://api.datamuse.com/words";   // free word-association service (no account)
const MIN_INTERVAL: f64 = 0.001;   // 1 ms
const MAX_INTERVAL: f64 = 120.0;   // longest the pacer stretches the delay after repeated 429s
const MAX_DELAY: f64 = 600.0;
const MAX_PRESETS: usize = 30;
const BUILD_MAX: usize = 500_000;  // most names the word builder makes for one scan
const LOG_MAX: usize = 3000;
const TEST_PACE: f64 = 0.1;        // seconds per name in test mode

// Only Latin-script languages: usernames allow just a-z, 0-9, _ and . (accents are folded).
pub const LANGUAGES: &[(&str, &str)] = &[
    ("Basque", "eu"), ("Breton", "br"), ("Catalan", "ca"), ("Croatian", "hr"), ("Czech", "cs"),
    ("Danish", "da"), ("Dutch", "nl"), ("English", "en"), ("English (Australia)", "en-AU"),
    ("English (Canada)", "en-CA"), ("English (South Africa)", "en-ZA"),
    ("English (United Kingdom)", "en-GB"), ("Esperanto", "eo"), ("Estonian", "et"),
    ("Faroese", "fo"), ("French", "fr"), ("Friulian", "fur"), ("Galician", "gl"),
    ("German", "de"), ("Hungarian", "hu"), ("Icelandic", "is"), ("Interlingua", "ia"),
    ("Interlingue", "ie"), ("Irish", "ga"), ("Italian", "it"), ("Kinyarwanda", "rw"),
    ("Klingon (Latin script)", "tlh-Latn"), ("Latin", "la"), ("Latvian", "lv"),
    ("Lithuanian", "lt"), ("Low German", "nds"), ("Luxembourgish", "lb"),
    ("Norwegian Bokmål", "nb"), ("Norwegian Nynorsk", "nn"), ("Occitan", "oc"),
    ("Polish", "pl"), ("Portuguese", "pt"), ("Portuguese (Portugal)", "pt-PT"),
    ("Romanian", "ro"), ("Scottish Gaelic", "gd"), ("Serbian (Latin script)", "sr-Latn"),
    ("Slovak", "sk"), ("Slovenian", "sl"), ("Spanish", "es"), ("Spanish (Argentina)", "es-AR"),
    ("Spanish (Mexico)", "es-MX"), ("Swedish", "sv"), ("Turkish", "tr"), ("Turkmen", "tk"),
    ("Vietnamese", "vi"), ("Welsh", "cy"), ("Western Frisian", "fy"),
];
const KEEP_CAPS: [&str; 4] = ["de", "lb", "nds", "tlh-Latn"];   // capitals matter (German nouns etc.)

// The Search tab's settings: what a preset saves and restores.
const SEARCH_KEYS: [&str; 23] = ["min", "max", "mode", "letters", "digits", "underscore", "period", "must", "place",
    "dict_lang", "dict_file", "wmin", "wmax", "dmin", "dmax", "stop_after", "skip_known",
    "build_on", "build_plain", "build_bases", "build_pre", "build_suf", "build_aff"];

pub(crate) fn lang_name(code: &str) -> &str {
    LANGUAGES.iter().find(|(_, c)| *c == code).map(|(n, _)| *n).unwrap_or(code)
}

pub fn now_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Local date and time: [year, month, day, hour, minute, second].
pub fn local_now() -> [u16; 6] {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::GetLocalTime;
        // SAFETY: GetLocalTime only fills the struct it is given.
        let t = unsafe {
            let mut t = std::mem::zeroed();
            GetLocalTime(&mut t);
            t
        };
        [t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond]
    }
    #[cfg(not(windows))]
    {
        let s = now_secs() as u64 % 86400;   // shortcut: UTC and no date off Windows; the app only ships for Windows
        [1970, 1, 1, (s / 3600) as u16, (s / 60 % 60) as u16, (s % 60) as u16]
    }
}

/// Local time as HH:MM:SS, for the log.
fn clock() -> String {
    let [.., h, m, s] = local_now();
    format!("{h:02}:{m:02}:{s:02}")
}

/// 1234567 -> "1,234,567" (Python's {:,}).
pub fn commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A count as JSON: a whole number when it fits, otherwise a (huge) float.
fn num(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 9e15 { json!(x as i64) } else { json!(x) }
}

fn s<'a>(cfg: &'a Map<String, Value>, k: &str) -> &'a str {
    cfg.get(k).and_then(Value::as_str).unwrap_or("")
}

fn b(cfg: &Map<String, Value>, k: &str) -> bool {
    cfg.get(k).map(truthy).unwrap_or(false)
}

fn int_or_zero(v: &str) -> Result<i64, ()> {
    let v = v.trim();
    if v.is_empty() { Ok(0) } else { v.parse().map_err(|_| ()) }
}

fn float_or_zero(v: &str) -> Result<f64, ()> {
    let v = v.trim();
    if v.is_empty() { Ok(0.0) } else { v.parse::<f64>().ok().filter(|x| x.is_finite()).ok_or(()) }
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
    pace: f64,
    switches: u64,
}

/// The scan and the word lists, shared by every request.
pub struct Scan {
    st: Mutex<State>,
    stop: AtomicBool,
    pause: AtomicBool,
    running: AtomicBool,
    starting: Mutex<()>,
    dict_cache: Mutex<Option<((String, PathBuf, bool), Arc<Vec<String>>)>>,
    pub dict_msg: Mutex<Value>,
    downloading: Mutex<HashSet<String>>,
}

impl Default for Scan {
    fn default() -> Scan {
        Scan {
            st: Mutex::new(State { log: vec![], seq: 0, found: vec![], error_names: vec![], stats: Stats::default(),
                                   status: "Idle".into(), status_kind: "idle".into(), total: 0.0, start_time: 0.0,
                                   pace: 0.0, switches: 0 }),
            stop: AtomicBool::new(false),
            pause: AtomicBool::new(false),
            running: AtomicBool::new(false),
            starting: Mutex::new(()),
            dict_cache: Mutex::new(None),
            dict_msg: Mutex::new(json!({"text": "", "kind": "muted"})),
            downloading: Mutex::new(HashSet::new()),
        }
    }
}

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Scan {
    pub fn running(&self) -> bool {
        self.running.load(SeqCst)
    }

    pub fn add_log(&self, text: &str, kind: &str) {
        let mut st = guard(&self.st);
        st.seq += 1;
        let id = st.seq;
        st.log.push(json!({"id": id, "t": clock(), "text": text, "kind": kind}));
        if st.log.len() > LOG_MAX {
            let extra = st.log.len() - LOG_MAX;
            st.log.drain(..extra);
        }
    }

    fn set_status(&self, text: &str, kind: &str) {
        if !self.stop.load(SeqCst) && !self.pause.load(SeqCst) {
            let mut st = guard(&self.st);
            st.status = text.into();
            st.status_kind = kind.into();
        }
    }

    /// Sleep up to `secs`, waking early if the scan is stopped.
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

    pub fn dict_label(&self, cfg: &Map<String, Value>) -> String {
        match s(cfg, "dict_lang") {
            "" => "Off (all combinations)".into(),
            "file" => format!("Custom list: {}", Path::new(s(cfg, "dict_file")).file_name().map(|f| f.to_string_lossy()).unwrap_or_default()),
            code => lang_name(code).into(),
        }
    }

    pub fn languages(&self, store: &Store) -> Value {
        let busy = guard(&self.downloading);
        LANGUAGES.iter().map(|(n, c)| json!({"name": n, "code": c, "downloaded": dict_path(store, c).is_file(),
                                             "downloading": busy.contains(*c)})).collect()
    }
}

pub fn snapshot(app: &App, since: u64) -> Value {
    let sc = &app.scan;
    let sec = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
    let st = guard(&sc.st);
    let running = sc.running();
    let paused = sc.pause.load(SeqCst);
    let elapsed = if st.start_time > 0.0 { now_secs() - st.start_time } else { 0.0 };
    let remaining = if st.total > 0.0 { (st.total - st.stats.checked as f64).max(0.0) } else { 0.0 };
    let status = if paused && running { "Paused".to_string() } else { st.status.clone() };
    let kind = if status == "Paused" { "warn".to_string() } else { st.status_kind.clone() };
    let account = match sec.active_index() {
        i if i >= 0 => sec.accounts[i as usize].label.clone(),
        _ if !sec.token.is_empty() => format!("token ...{}", crate::secrets::tail(&sec.token)),
        _ => String::new(),
    };
    let log: Vec<&Value> = st.log.iter().filter(|e| e["id"].as_u64().unwrap_or(0) > since).collect();
    json!({"running": running, "paused": paused, "status": status, "status_kind": kind,
           "stats": st.stats.json(), "total": num(st.total), "elapsed": elapsed,
           "eta": if running && st.pace > 0.0 { remaining * st.pace } else { 0.0 },
           "pace": st.pace, "found": &st.found[st.found.len().saturating_sub(500)..],
           "errors_pending": st.error_names.len(), "account": account, "active": sec.active_index(),
           "switches": st.switches, "token_alerts": &sec.alerts[sec.alerts.len().saturating_sub(10)..],
           "log": &log[log.len().saturating_sub(600)..], "seq": st.seq})
}

// ------------------------------------------------------------------ word lists

pub(crate) fn dict_path(store: &Store, code: &str) -> PathBuf {
    store.paths.dicts.join(format!("{code}.dic"))
}

pub fn results_file(store: &Store, cfg: &Map<String, Value>) -> PathBuf {
    let p = s(cfg, "results_path");
    let parent_ok = !p.is_empty() && Path::new(p).parent().map(|d| d.as_os_str().is_empty() || d.is_dir()).unwrap_or(false);
    if parent_ok { PathBuf::from(p) } else { store.paths.results.clone() }
}

pub(crate) fn dict_words(app: &App, cfg: &Map<String, Value>) -> Result<Arc<Vec<String>>, String> {
    let spec = s(cfg, "dict_lang");
    let path = if spec == "file" { PathBuf::from(s(cfg, "dict_file")) } else { dict_path(&app.store, spec) };
    let skip = b(cfg, "dict_skip_caps") && !KEEP_CAPS.contains(&spec);
    let key = (spec.to_string(), path.clone(), skip);
    let mut cache = guard(&app.scan.dict_cache);
    if let Some((k, words)) = cache.as_ref() {
        if *k == key {
            return Ok(words.clone());
        }
    }
    if !path.is_file() {
        let what = if spec == "file" { "The chosen word list file is missing.".to_string() }
                   else { format!("The {} dictionary hasn't been downloaded yet.", lang_name(spec)) };
        return Err(format!("{what} Open the Dictionary tab and pick a language."));
    }
    let bytes = fs::read(&path).map_err(|e| format!("Couldn't read the dictionary: {e}"))?;
    let words = Arc::new(names::parse_wordlist(&String::from_utf8_lossy(&bytes), skip));
    *cache = Some((key, words.clone()));
    Ok(words)
}

pub(crate) fn set_dict_msg(app: &App, text: String, kind: &str) {
    *guard(&app.scan.dict_msg) = json!({"text": text, "kind": kind});
}

fn download_dict(app: Shared, code: String) {
    let name = lang_name(&code).to_string();
    let res = (|| -> Result<(), String> {
        let mut r = crate::accounts::agent().get(&DICT_URL.replace("{code}", &code)).config().timeout_global(Some(Duration::from_secs(60)))
            .http_status_as_error(false).build().call().map_err(|e| e.to_string())?;
        if r.status() != 200 {
            return Err(format!("server answered HTTP {}", r.status().as_u16()));
        }
        let data = r.body_mut().with_config().limit(64 << 20).read_to_vec().map_err(|e| e.to_string())?;
        fs::create_dir_all(&app.store.paths.dicts).map_err(|e| e.to_string())?;
        let dest = dict_path(&app.store, &code);
        let tmp = dest.with_extension("dic.part");
        fs::write(&tmp, data).map_err(|e| e.to_string())?;
        fs::rename(&tmp, &dest).map_err(|e| e.to_string())?;
        Ok(())
    })();
    match res {
        Ok(()) => {
            app.store.patch(obj(json!({"dict_lang": code, "dict_file": ""})));
            match dict_words(&app, &app.store.merged()) {
                Ok(w) => set_dict_msg(&app, format!("{name} ready: {} usable words.", commas(w.len() as u64)), "ok"),
                Err(e) => set_dict_msg(&app, e, "err"),
            }
        }
        Err(e) => set_dict_msg(&app, format!("Couldn't download {name}: {e}"), "err"),
    }
    guard(&app.scan.downloading).remove(&code);
}

fn obj(v: Value) -> Map<String, Value> {
    match v { Value::Object(m) => m, _ => Map::new() }
}

/// Words related to the describing words (e.g. "dark, ocean" -> shadow, abyss, tide...).
/// Only those describing words are sent, to the word service.
pub(crate) fn described_words(text: &str) -> Result<(Vec<String>, Vec<String>, bool), PlanError> {
    let mut seeds: Vec<String> = vec![];
    for w in text.to_lowercase().split(|c: char| c.is_whitespace() || ",;/".contains(c)) {
        if (2..=20).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_lowercase()) && !seeds.iter().any(|x| x == w) {
            seeds.push(w.into());
        }
    }
    seeds.truncate(10);
    if seeds.is_empty() {
        return Err(plan_err("Describe", "Type a few describing words, for example: dark, ocean, fast."));
    }
    let (mut found, mut failed) = (seeds.clone(), 0);
    for w in &seeds {
        let res = crate::accounts::agent().get(DESCRIBE_URL).query("ml", w).query("max", "80").config()
            .timeout_global(Some(Duration::from_secs(10))).build().call()
            .map_err(|e| e.to_string())
            .and_then(|mut r| r.body_mut().read_to_string().map_err(|e| e.to_string()));
        match res.ok().and_then(|t| serde_json::from_str::<Vec<Value>>(&t).ok()) {
            Some(items) => {
                for it in items {
                    let word = it["word"].as_str().unwrap_or("").to_lowercase();
                    if (2..=16).contains(&word.len()) && word.bytes().all(|b| b.is_ascii_lowercase()) {
                        found.push(word);
                    }
                }
            }
            None => failed += 1,
        }
    }
    let mut seen = HashSet::new();
    found.retain(|w| seen.insert(w.clone()));
    let offline = failed == seeds.len();
    Ok((seeds, found, offline))
}

// ------------------------------------------------------------------ plans

fn charset(cfg: &Map<String, Value>) -> Vec<u8> {
    let mut custom: Vec<u8> = vec![];
    for c in s(cfg, "custom_chars").to_lowercase().bytes() {
        if (c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'.') && !custom.contains(&c) {
            custom.push(c);
        }
    }
    if !custom.is_empty() {
        return custom;
    }
    let mut out = vec![];
    if b(cfg, "letters") { out.extend(b'a'..=b'z'); }
    if b(cfg, "digits") { out.extend(b'0'..=b'9'); }
    if b(cfg, "underscore") { out.push(b'_'); }
    if b(cfg, "period") { out.push(b'.'); }
    out
}

fn read_pacing(cfg: &Map<String, Value>, p: &mut Plan) -> Result<(), PlanError> {
    let bad = || plan_err("Invalid input", "Delays, breaks and stop limits must be numbers.");
    let dmin: f64 = s(cfg, "dmin").trim().parse().map_err(|_| bad())?;
    let dmax: f64 = s(cfg, "dmax").trim().parse().map_err(|_| bad())?;
    let break_every = int_or_zero(s(cfg, "break_every")).map_err(|_| bad())?;
    let break_secs = float_or_zero(s(cfg, "break_secs")).map_err(|_| bad())?;
    let time_limit = float_or_zero(s(cfg, "time_limit")).map_err(|_| bad())?;
    let stop_after = int_or_zero(s(cfg, "stop_after")).map_err(|_| bad())?;
    if !(MIN_INTERVAL <= dmin && dmin <= dmax && dmax <= MAX_DELAY) {
        return Err(plan_err("Invalid delay", format!("Delay must satisfy {} <= from <= to <= {} ms.", MIN_INTERVAL * 1000.0, MAX_DELAY * 1000.0)));
    }
    if break_every < 0 || break_secs < 0.0 || time_limit < 0.0 || stop_after < 0 || break_secs > 3600.0 {
        return Err(plan_err("Invalid input", "Break, time limit and 'stop after' can't be negative (a break can last at most an hour)."));
    }
    (p.dmin, p.dmax, p.delay) = (dmin, dmax, (dmin + dmax) / 2.0);
    (p.break_every, p.break_secs, p.time_limit, p.stop_after) = (break_every as u64, break_secs, time_limit, stop_after as u64);
    Ok(())
}

/// "neo, pro ultra" -> ["neo", "pro", "ultra"] (cleaned like the other name text).
pub(crate) fn affix_list(text: &str, label: &str) -> Result<Vec<String>, PlanError> {
    let mut out: Vec<String> = vec![];
    for part in text.split(|c: char| c == ',' || c.is_whitespace()).filter(|p| !p.is_empty()) {
        let x = fold_text(part).ok_or_else(|| plan_err(label, format!("'{part}' can only use letters a-z, digits, _ and . (no two periods in a row).")))?;
        if !out.contains(&x) {
            out.push(x);
        }
    }
    Ok(out)
}

/// Word builder: each base word with each prefix in front, each suffix behind, and both together.
pub(crate) fn built_words(cfg: &Map<String, Value>, lo: usize, hi: usize, must: &str, exclude: &[String], pool: Option<&[String]>)
    -> Result<(Vec<String>, usize), PlanError> {
    let pre = affix_list(s(cfg, "build_pre"), "Prefixes")?;
    let suf = affix_list(s(cfg, "build_suf"), "Suffixes")?;
    let aff = affix_list(s(cfg, "build_aff"), "Either side")?;
    let mut bases = if !s(cfg, "build_bases").trim().is_empty() {
        affix_list(s(cfg, "build_bases"), "Base words")?
    } else if let Some(p) = pool {
        p.to_vec()
    } else {
        return Err(plan_err("Word builder", "Type some base words, or turn on a word list (Real words or Describe the names) for the builder to use."));
    };
    let uniq = |a: &[String], b: &[String]| { let mut v: Vec<String> = vec![]; for x in a.iter().chain(b) { if !v.contains(x) { v.push(x.clone()); } } v };
    let (fronts, backs) = (uniq(&pre, &aff), uniq(&suf, &aff));
    if fronts.is_empty() && backs.is_empty() {
        return Err(plan_err("Word builder", "Add at least one prefix, suffix or either-side part."));
    }
    names::shuffle(&mut bases);                     // a new random mix each scan
    let (mut seen, mut out) = (HashSet::new(), vec![]);
    let fits = |name: &String| (lo..=hi).contains(&name.len()) && !name.contains("..") && (must.is_empty() || name.contains(must))
        && !exclude.iter().any(|x| name.contains(x.as_str()));
    let add = |name: String, seen: &mut HashSet<String>, out: &mut Vec<String>| if fits(&name) && seen.insert(name.clone()) { out.push(name) };
    let plain = b(cfg, "build_plain");
    for base in &bases {
        if plain { add(base.clone(), &mut seen, &mut out); }
        for f in &fronts { add(format!("{f}{base}"), &mut seen, &mut out); }
        for k in &backs { add(format!("{base}{k}"), &mut seen, &mut out); }
        for f in &fronts { for k in &backs { add(format!("{f}{base}{k}"), &mut seen, &mut out); } }
        if seen.len() >= BUILD_MAX { break; }
    }
    if out.is_empty() {
        return Err(plan_err("Word builder", format!("None of the built words fit your length setting ({lo}-{hi} characters after Start/End text). Raise 'To' under Length or use shorter parts.")));
    }
    out.truncate(BUILD_MAX);
    Ok((out, bases.len()))
}

fn rating_range(cfg: &Map<String, Value>) -> Option<(u32, u32)> {
    let n = |k: &str, d: i64| -> i64 {
        match s(cfg, k).trim() { "" => d, t => t.parse::<i64>().map(|x| x.clamp(0, 10)).unwrap_or(d) }
    };
    let (mut lo, mut hi) = (n("min_rating", 0), n("max_rating", 10));
    if lo > hi { std::mem::swap(&mut lo, &mut hi); }
    if (lo, hi) == (0, 10) { None } else { Some((lo as u32, hi as u32)) }
}

/// Check the settings and turn them into a plan (or say what's wrong).
pub fn build_plan(app: &App, cfg: &Map<String, Value>) -> Result<Plan, PlanError> {
    let mut p = Plan { place: s(cfg, "place").into(), skip_known: b(cfg, "skip_known"), ..Default::default() };
    read_pacing(cfg, &mut p)?;
    let bad = || plan_err("Invalid input", "Lengths and max names must be numbers.");
    let lo: i64 = s(cfg, "min").trim().parse().map_err(|_| bad())?;
    let hi: i64 = s(cfg, "max").trim().parse().map_err(|_| bad())?;
    let limit = int_or_zero(s(cfg, "limit")).map_err(|_| bad())?;
    if lo < 2 || hi > 32 || lo > hi {
        return Err(plan_err("Invalid length", "Lengths must satisfy 2 <= min <= max <= 32 (Discord's limit)."));
    }
    if limit < 0 {
        return Err(plan_err("Invalid input", "Max names can't be negative."));
    }
    p.chars = charset(cfg);
    if p.chars.is_empty() {
        return Err(plan_err("No characters", "Turn on at least one character type (Search tab)."));
    }
    let bad_txt = "can only use letters a-z (accents are removed), digits, _ and . - and no two periods in a row.";
    let aff = |key: &str, label: &str| -> Result<String, PlanError> {
        let raw = s(cfg, key).trim();
        if raw.is_empty() { return Ok(String::new()); }
        fold_text(raw).ok_or_else(|| plan_err(label, format!("That text {bad_txt}")))
    };
    let (pre, suf) = (aff("prefix", "Start with")?, aff("suffix", "End with")?);
    let affix = (pre.len() + suf.len()) as i64;
    let (tot_lo, tot_hi) = (lo, hi);
    let (lo, hi) = ((lo - affix).max(1), hi - affix);
    if hi < 1 {
        return Err(plan_err("Start / end text", format!("'{pre}' + '{suf}' already use {affix} characters, which leaves no room under your max length ({tot_hi}).")));
    }
    let (lo, hi) = (lo as usize, hi as usize);
    let mut must = String::new();
    let raw = s(cfg, "must").trim();
    if !raw.is_empty() {
        must = fold_text(raw).ok_or_else(|| plan_err("Must contain", format!("That text {bad_txt}")))?;
        if must.len() > hi {
            return Err(plan_err("Must contain", format!("'{must}' has {} characters, which is longer than the {hi} left under your max length ({tot_hi}).", must.len())));
        }
    }
    let mut exclude: Vec<String> = vec![];
    for part in s(cfg, "exclude").split(|c: char| c == ',' || c.is_whitespace()) {
        if let Some(x) = fold_text(part) {
            if !exclude.contains(&x) { exclude.push(x); }
        }
    }
    if exclude.iter().any(|x| must.contains(x.as_str()) || pre.contains(x.as_str()) || suf.contains(x.as_str())) {
        return Err(plan_err("Skip names containing", "Your 'must contain' / start / end text includes something you asked to skip."));
    }
    let (mut wmin, mut wmax) = (1, 1);
    let (dict_on, build_on) = (!s(cfg, "dict_lang").is_empty(), b(cfg, "build_on"));
    if dict_on || build_on {
        let e = || plan_err("Words per name", "Words per name must be whole numbers.");
        wmin = s(cfg, "wmin").trim().parse::<usize>().map_err(|_| e())?;
        wmax = s(cfg, "wmax").trim().parse::<usize>().map_err(|_| e())?;
        if !(1 <= wmin && wmin <= wmax && wmax <= MAX_WORDS) {
            return Err(plan_err("Words per name", format!("Words per name must satisfy 1 <= from <= to <= {MAX_WORDS}.")));
        }
        if dict_on {
            let pool = dict_words(app, cfg).map_err(|e| plan_err("Dictionary", e))?;
            let skip_must = if build_on { "" } else { must.as_str() };
            p.words = Some(pool.iter().filter(|w| w.len() <= hi && w.as_str() != skip_must && w.bytes().all(|c| p.chars.contains(&c))
                                              && !exclude.iter().any(|x| w.contains(x.as_str()))).cloned().collect());
        }
        if build_on {                                     // one built word per name; 'must contain' checked here
            let (words, nbase) = built_words(cfg, lo, hi, &must, &exclude, p.words.as_deref())?;
            p.built = Some((nbase, words.len()));
            p.words = Some(words);
            (wmin, wmax) = (1, 1);
            must.clear();
        }
    }
    p.sequential = s(cfg, "mode") == "shortest" && p.built.is_none();   // built names are always picked at random
    (p.lo, p.hi, p.tot_lo, p.tot_hi, p.limit) = (lo, hi, tot_lo as usize, tot_hi as usize, limit as u64);
    (p.wmin, p.wmax, p.must, p.prefix, p.suffix, p.exclude) = (wmin, wmax, must, pre, suf, exclude);
    p.results_file = results_file(&app.store, cfg);
    if count_names(&p) == 0.0 {
        return Err(plan_err("Nothing to search", "These settings can't produce any names. Check the lengths, words per name, dictionary and 'must contain' text."));
    }
    Ok(p)
}

/// A plan that checks exactly the names in a list.
fn names_plan(app: &App, cfg: &Map<String, Value>, list: Vec<String>) -> Result<Plan, PlanError> {
    let mut p = Plan { lo: 2, hi: 32, tot_lo: 2, tot_hi: 32, words: Some(list), wmin: 1, wmax: 1, place: "any".into(),
                       sequential: true, results_file: results_file(&app.store, cfg), ..Default::default() };
    read_pacing(cfg, &mut p)?;
    Ok(p)
}

// ------------------------------------------------------------------ pacing

/// When the next check may be sent: a random gap between the user's delays, stretched x1.5 after each 429
/// (up to MAX_INTERVAL) and eased back after a clean streak. Discord's rate-limit headers are honoured too.
struct Pacer {
    dmin: f64,
    dmax: f64,
    factor: f64,
    streak: u32,
    next_at: Instant,
}

impl Pacer {
    fn new(dmin: f64, dmax: f64) -> Pacer {
        let dmin = dmin.max(MIN_INTERVAL);
        Pacer { dmin, dmax: dmax.max(dmin), factor: 1.0, streak: 0, next_at: Instant::now() }
    }

    fn interval(&self) -> f64 {
        (self.dmin + self.dmax) / 2.0 * self.factor
    }

    fn gap(&self) -> f64 {
        rand::rng().random_range(self.dmin..=self.dmax) * self.factor
    }

    fn wait_time(&self) -> f64 {
        self.next_at.saturating_duration_since(Instant::now()).as_secs_f64()
    }

    fn ok(&mut self, remaining: Option<&str>, reset_after: Option<&str>) {
        self.streak += 1;
        if self.streak >= 25 {
            self.streak = 0;
            self.factor = (self.factor * 0.9).max(1.0);
        }
        let (now, gap) = (Instant::now(), Duration::from_secs_f64(self.gap()));
        self.next_at = self.next_at.max(now.checked_sub(gap).unwrap_or(now)) + gap;
        if remaining.and_then(|r| r.trim().parse::<i64>().ok()) == Some(0) {   // bucket empty: wait for it, don't provoke a 429
            let reset: f64 = reset_after.and_then(|r| r.trim().parse().ok()).filter(|x: &f64| x.is_finite() && *x >= 0.0).unwrap_or(0.0);
            self.next_at = self.next_at.max(now + Duration::from_secs_f64(reset + 0.1));
        }
    }

    fn limited(&mut self, retry_after: f64) {
        self.streak = 0;
        self.factor = (self.factor * 1.5).min((MAX_INTERVAL / ((self.dmin + self.dmax) / 2.0)).max(1.0));
        self.next_at = Instant::now() + Duration::from_secs_f64(retry_after + rand::rng().random_range(0.2..0.8));
    }
}

// ------------------------------------------------------------------ the scan

fn reset(app: &App, status: &str, total: f64) {
    let mut st = guard(&app.scan.st);
    st.error_names.clear();
    app.scan.stop.store(false, SeqCst);
    app.scan.pause.store(false, SeqCst);
    st.stats = Stats::default();
    st.total = total;
    st.start_time = now_secs();
    st.status = status.into();
    st.status_kind = "run".into();
    st.switches = 0;
}

fn finish(app: &App, status: String, kind: &str) {
    app.scan.pause.store(false, SeqCst);
    let mut st = guard(&app.scan.st);
    st.pace = 0.0;
    st.status = status;
    st.status_kind = kind.into();
}

pub fn start(app: &Shared, list: Option<Vec<String>>) -> Result<Value, PlanError> {
    let Ok(_one) = app.scan.starting.try_lock() else {
        return Err(plan_err("Already running", "A scan is already starting."));   // a double click must not start two
    };
    if app.scan.running() {
        return Err(plan_err("Already running", "A scan is already running."));
    }
    let cfg = app.store.merged();
    let is_list = list.is_some();
    let count = list.as_ref().map(Vec::len).unwrap_or(0);
    let mut p = match list {
        Some(l) => names_plan(app, &cfg, l)?,
        None => build_plan(app, &cfg)?,
    };
    p.rating = if is_list { None } else { rating_range(&cfg) };
    let total = count_names(&p);

    if b(&cfg, "test_mode") {
        reset(app, "Test mode", total);
        let what = if is_list { format!("{} listed name(s)", commas(count as u64)) } else { format!("names, lengths {}-{}", p.tot_lo, p.tot_hi) };
        app.scan.add_log(&format!("TEST MODE: generating {what}. Nothing is checked or saved, and Discord isn't contacted."), "warn");
        app.scan.running.store(true, SeqCst);
        let a = app.clone();
        std::thread::spawn(move || run_test(&a, &p));
        return Ok(json!({"ok": true, "total": num(total), "eta": total * TEST_PACE, "test": true}));
    }
    let token = app.secrets.lock().unwrap_or_else(|e| e.into_inner()).token.clone();
    if token.is_empty() {
        return Err(plan_err("No token", "Add your token first (Account tab), or turn on Test mode in Personalization."));
    }
    let hooks = if b(&cfg, "hook_on") {
        let urls = crate::webhook::hooks(app);
        if urls.is_empty() {
            return Err(plan_err("Webhook", "Webhook notifications are on but no Discord webhook URL is set (Webhook tab)."));
        }
        crate::webhook::check_hooks(&urls)?;
        urls
    } else {
        vec![]
    };
    let hook = (hooks, crate::webhook::hook_cfg(&cfg), b(&cfg, "hook_done"));
    let ntfy_topic = if b(&cfg, "ntfy_on") {
        let topic = as_text(&cfg["ntfy_topic"]).trim().to_string();
        if !crate::ntfy::valid_topic(&topic) {
            return Err(plan_err("Phone notifications", "Phone notifications are on but no ntfy topic is set (Webhook tab)."));
        }
        Some(topic)
    } else {
        None
    };
    let auto_switch = b(&cfg, "auto_switch");
    if auto_switch && app.secrets.lock().unwrap_or_else(|e| e.into_inner()).accounts.iter().filter(|a| !a.bad).count() < 2 {
        app.scan.add_log("Auto-switch is on, but you have fewer than 2 usable saved accounts, so rate limits will just be waited out.", "warn");
    }
    reset(app, "Scanning", total);
    let mut extra = if p.must.is_empty() { String::new() } else { format!(", must contain '{}' ({})", p.must, p.place) };
    if !p.prefix.is_empty() || !p.suffix.is_empty() {
        extra += &format!(", start '{}' end '{}'", p.prefix, p.suffix);
    }
    let pace = format!("delay {}-{} s", p.dmin, p.dmax);
    let msg = if is_list {
        format!("Checking {} listed name(s), {pace}", commas(count as u64))
    } else if let Some(w) = &p.words {
        format!("Scan started: {} dictionary ({} words), {}-{} word(s) per name, lengths {}-{}{extra}, {pace}",
                app.scan.dict_label(&cfg), commas(w.len() as u64), p.wmin, p.wmax, p.tot_lo, p.tot_hi)
    } else {
        format!("Scan started: lengths {}-{}, charset '{}'{extra}, {pace}", p.tot_lo, p.tot_hi, String::from_utf8_lossy(&p.chars))
    };
    app.scan.add_log(&msg, "info");
    app.scan.running.store(true, SeqCst);
    let a = app.clone();
    let eta = total * p.delay;
    std::thread::spawn(move || run(&a, &p, token, auto_switch, hook, ntfy_topic));
    Ok(json!({"ok": true, "total": num(total), "eta": eta}))
}

/// Test mode: make names exactly like a scan, but check nothing, save nothing and never contact Discord.
fn run_test(app: &App, p: &Plan) {
    let sc = &app.scan;
    let (mut reason, mut low) = ("Finished".to_string(), 0u64);
    let t0 = now_secs();
    for_each_name(p, &mut |name: &str| {
        if out_of_range(name, p.rating) {
            low += 1;
            return true;
        }
        sc.wait_while_paused();
        if sc.stop.load(SeqCst) {
            reason = "Stopped".into();
            return false;
        }
        if p.time_limit > 0.0 && now_secs() - t0 > p.time_limit * 60.0 {
            reason = "Done: time limit reached".into();
            return false;
        }
        guard(&sc.st).stats.checked += 1;
        sc.add_log(name, "test");               // shown, rated, in the Scan tab's Test names window
        sc.wait(TEST_PACE);
        true
    });
    finish(app, format!("Test {}", reason.split(':').next().unwrap_or("").to_lowercase()), "idle");
    if low > 0 {
        sc.add_log(&format!("Skipped {} names not rated {}.", commas(low), range_text(p.rating.unwrap_or((0, 10)))), "info");
    }
    let checked = guard(&sc.st).stats.checked;
    sc.add_log(&format!("Test mode {}: {} name(s) generated. Nothing was checked or saved.", reason.to_lowercase(), commas(checked)), "info");
    sc.running.store(false, SeqCst);
}

fn read_names(path: &Path, into: &mut HashSet<String>) {
    if let Ok(t) = fs::read_to_string(path) {
        into.extend(t.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from));
    }
}

/// Move to the next saved account that isn't rejected or still cooling down. If every account is cooling
/// down, wait for the one that frees up first - unless that's no sooner than the current one (then false).
fn switch_account(app: &App, tok_used: &str, cooldown: &HashMap<String, Instant>, why: &str, force: bool) -> bool {
    let free_in;
    {
        let mut sec = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
        let n = sec.accounts.len();
        if n < 2 {
            return false;
        }
        let now = Instant::now();
        let left = |t: &str| cooldown.get(t).map(|w| w.saturating_duration_since(now).as_secs_f64()).unwrap_or(0.0);
        let cur = sec.accounts.iter().position(|a| a.token == tok_used).map(|i| i as i64).unwrap_or(-1);
        let options: Vec<usize> = (1..=n as i64).map(|k| (cur + k).rem_euclid(n as i64) as usize)
            .filter(|&i| !sec.accounts[i].bad && sec.accounts[i].token != tok_used).collect();
        if options.is_empty() {
            return false;
        }
        let pick = options.iter().copied().find(|&i| left(&sec.accounts[i].token) <= 0.0)
            .unwrap_or_else(|| *options.iter().min_by(|a, b| left(&sec.accounts[**a].token).total_cmp(&left(&sec.accounts[**b].token))).unwrap_or(&options[0]));
        free_in = left(&sec.accounts[pick].token);
        if !force && free_in >= left(tok_used) {
            return false;                       // nobody frees up sooner than the current account
        }
        let old = if cur >= 0 { sec.accounts[cur as usize].label.clone() } else { "current account".into() };
        let new = sec.accounts[pick].label.clone();
        sec.token = sec.accounts[pick].token.clone();
        sec.save(&app.store);
        guard(&app.scan.st).switches += 1;
        let wait = if free_in > 0.0 { format!(" (waiting {free_in:.0}s for it)") } else { String::new() };
        drop(sec);
        app.scan.add_log(&format!("'{old}' {why} - switched to '{new}'{wait}"), "warn");
    }
    if free_in > 0.0 {
        app.scan.set_status("All accounts limited", "warn");
        app.scan.wait(free_in);
        app.scan.set_status("Scanning", "run");
    }
    true
}

enum Outcome {
    Available,
    Taken,
    Error(String),
}

fn run(app: &App, p: &Plan, first_token: String, auto_switch: bool, (hooks, hook_cfg, hook_done): (Vec<String>, crate::webhook::HookCfg, bool),
       ntfy_topic: Option<String>) {
    let sc = &app.scan;
    let agent: ureq::Agent = ureq::Agent::config_builder().tls_config(crate::accounts::tls()).http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(15))).build().into();
    let mut pacer = Pacer::new(p.dmin, p.dmax);
    let mut cooldown: HashMap<String, Instant> = HashMap::new();   // token -> when its rate limit ends
    let rfile = p.results_file.clone();
    let checked_path = app.store.paths.checked.clone();
    let gfile = app.store.paths.graveyard.clone();
    let mut known_available: HashSet<String> = HashSet::new();   // for the Graveyard: available names, re-checked here
    read_names(&rfile, &mut known_available);
    let mut done_before = HashSet::new();
    if p.skip_known {
        read_names(&checked_path, &mut done_before);
        read_names(&rfile, &mut done_before);
    }
    let mut checked_f = fs::OpenOptions::new().create(true).append(true).open(&checked_path).ok();
    let (mut skipped, mut low_rated, mut last_break, mut n) = (0u64, 0u64, 0u64, Stats::default());
    let mut reason = "Finished".to_string();
    let t0 = now_secs();
    let mut rng = rand::rng();
    let mut found_names: Vec<String> = vec![];

    for_each_name(p, &mut |name: &str| {
        if sc.stop.load(SeqCst) {
            reason = "Stopped".into();
            return false;
        }
        if done_before.contains(name) {
            skipped += 1;
            return true;
        }
        if out_of_range(name, p.rating) {
            low_rated += 1;                     // outside the rating range: never sent to Discord
            return true;
        }
        if p.time_limit > 0.0 && now_secs() - t0 > p.time_limit * 60.0 {
            reason = "Done: time limit reached".into();
            return false;
        }
        if p.break_every > 0 && p.break_secs > 0.0 && n.checked - last_break >= p.break_every {
            last_break = n.checked;
            let secs = p.break_secs * rng.random_range(0.9..=1.1);
            sc.add_log(&format!("Taking a {secs:.0}s break..."), "info");
            sc.set_status("Break", "warn");
            sc.wait(secs);
            sc.set_status("Scanning", "run");
        }
        sc.wait(pacer.wait_time());
        let mut retries = 0;
        let outcome = loop {
            sc.wait_while_paused();
            if sc.stop.load(SeqCst) {
                break None;
            }
            let tok_used = match app.secrets.lock().unwrap_or_else(|e| e.into_inner()).token.clone() {
                t if t.is_empty() => first_token.clone(),
                t => t,                          // follows account switches mid-scan
            };
            let body = json!({"username": name}).to_string();
            let mut r = match agent.post(CHECK_URL).header("Authorization", &tok_used).content_type("application/json").send(body.as_str()) {
                Ok(r) => r,
                Err(e) => {
                    retries += 1;
                    if retries > 3 {
                        break Some(Outcome::Error(format!("network error: {e}")));
                    }
                    sc.add_log(&format!("Network error, retrying ({retries}/3)..."), "warn");
                    sc.wait(5.0);
                    continue;
                }
            };
            let status = r.status().as_u16();
            let header = |k: &str| r.headers().get(k).and_then(|v| v.to_str().ok()).map(String::from);
            let (remaining, reset_after, retry_hdr) = (header("X-RateLimit-Remaining"), header("X-RateLimit-Reset-After"), header("Retry-After"));
            let text = r.body_mut().with_config().limit(1 << 20).read_to_string().unwrap_or_default();
            if status == 429 {
                let wait = retry_hdr.and_then(|h| h.trim().parse::<f64>().ok())
                    .or_else(|| serde_json::from_str::<Value>(&text).ok().and_then(|v| v["retry_after"].as_f64()))
                    .filter(|w| w.is_finite() && *w >= 0.0).unwrap_or(5.0);
                cooldown.insert(tok_used.clone(), Instant::now() + Duration::from_secs_f64(wait));
                if auto_switch && switch_account(app, &tok_used, &cooldown, "was rate limited", false) {
                    // the new account carries on after the normal delay; no slow-down needed
                    pacer.next_at = Instant::now() + Duration::from_secs_f64(rng.random_range(p.dmin..=p.dmax));
                    sc.wait(pacer.wait_time());
                    continue;
                }
                pacer.limited(wait);
                sc.add_log(&format!("Rate limited. Waiting {wait:.1}s, slowing to {:.2}s/req", pacer.interval()), "warn");
                sc.set_status("Rate limited", "warn");
                sc.wait(pacer.wait_time());
                sc.set_status("Scanning", "run");
                continue;
            }
            if status == 401 || status == 403 {
                let why = token_problem(status, &text);
                let label = {
                    let mut sec = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
                    let label = sec.accounts.iter().find(|a| a.token == tok_used).map(|a| a.label.clone()).unwrap_or_default();
                    sec.flag(&app.store, &tok_used, &why);
                    label
                };
                if auto_switch && switch_account(app, &tok_used, &cooldown, &format!("stopped working ({why})"), true) {
                    continue;
                }
                let who = if label.is_empty() { String::new() } else { format!(" for '{label}'") };
                sc.add_log(&format!("Token{who} stopped working: {why}. Stopping - switch account and start again."), "err");
                reason = "Token not working".into();
                sc.stop.store(true, SeqCst);
                break None;
            }
            let Ok(data) = serde_json::from_str::<Value>(&text) else {
                break Some(Outcome::Error(format!("bad response (HTTP {status})")));
            };
            pacer.ok(remaining.as_deref(), reset_after.as_deref());
            guard(&sc.st).pace = pacer.interval();
            done_before.insert(name.to_string());
            break Some(match data.get("taken") {
                Some(Value::Bool(true)) => Outcome::Taken,
                Some(Value::Bool(false)) => Outcome::Available,
                _ => Outcome::Error(data.get("message").map(as_text).unwrap_or_else(|| data.to_string())),
            });
        };
        match outcome {
            Some(Outcome::Taken) => {
                if let Some(f) = checked_f.as_mut() {
                    let _ = writeln!(f, "{name}");
                }
                n.taken += 1;
                n.checked += 1;
                let mut st = guard(&sc.st);
                st.stats.checked += 1;
                st.stats.taken += 1;
                drop(st);
                sc.add_log(&format!("{name}  taken"), "taken");
                if known_available.remove(name) {         // was available, re-checked, and lost: to the Graveyard
                    if let Ok(text) = fs::read_to_string(&rfile) {
                        let kept: Vec<&str> = text.lines().filter(|l| l.trim() != name).collect();
                        let mut out = kept.join("\n");
                        if !kept.is_empty() { out.push('\n'); }
                        let _ = fs::write(&rfile, out);
                    }
                    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&gfile) {
                        let _ = writeln!(f, "{}", json!({"name": name, "at": now_secs() as u64}));
                    }
                    sc.add_log(&format!("{name}  was available, now taken again - moved to the Graveyard"), "warn");
                }
            }
            Some(Outcome::Available) => {
                let saved = fs::OpenOptions::new().create(true).append(true).open(&rfile).and_then(|mut f| writeln!(f, "{name}"));
                if let Err(e) = saved {
                    sc.add_log(&format!("Couldn't save '{name}' to {}: {e}", rfile.display()), "err");
                }
                if !hooks.is_empty() {
                    crate::webhook::announce(app, &hooks, &hook_cfg, name, n.available, n.checked);
                }
                if let Some(topic) = &ntfy_topic {
                    crate::ntfy::announce(app, topic, name, n.available + 1);
                }
                found_names.push(name.to_string());
                crate::tray::found(&app.store.merged(), name);
                n.available += 1;
                n.checked += 1;
                let mut st = guard(&sc.st);
                st.stats.checked += 1;
                st.stats.available += 1;
                st.found.push(name.to_string());
                drop(st);
                sc.add_log(&format!("{name}  AVAILABLE"), "ok");
                if p.stop_after > 0 && n.available >= p.stop_after {
                    reason = format!("Done: found {} name(s)", n.available);
                    sc.stop.store(true, SeqCst);
                }
            }
            Some(Outcome::Error(e)) => {
                n.errors += 1;
                n.checked += 1;
                let mut st = guard(&sc.st);
                st.stats.checked += 1;
                st.stats.errors += 1;
                if st.error_names.len() < 5000 {
                    st.error_names.push(name.to_string());
                }
                drop(st);
                sc.add_log(&format!("{name}  error: {e}"), "err");
            }
            None => {}
        }
        if sc.stop.load(SeqCst) {
            if reason == "Finished" {
                reason = "Stopped".into();
            }
            return false;
        }
        true
    });
    if skipped > 0 {
        sc.add_log(&format!("Skipped {} names checked in earlier runs.", commas(skipped)), "info");
    }
    if low_rated > 0 {
        sc.add_log(&format!("Skipped {} names not rated {}.", commas(low_rated), range_text(p.rating.unwrap_or((0, 10)))), "info");
    }
    if !hooks.is_empty() && hook_done && reason != "Token not working" {
        crate::webhook::summary(app, &hooks, hook_cfg.color, &reason, [n.checked, n.available, n.taken, n.errors], now_secs() - t0, &found_names);
    }
    let kind = if reason == "Token not working" { "err" } else { "idle" };
    finish(app, reason.split(':').next().unwrap_or("").to_string(), kind);
    let found = guard(&sc.st).stats.available;
    sc.add_log(&format!("{reason}. {found} available name(s) saved to {}", rfile.display()), "info");
    sc.running.store(false, SeqCst);
}

// ------------------------------------------------------------------ requests

pub fn estimate(app: &App, body: &Map<String, Value>) -> Value {
    let mut cfg = app.store.merged();
    cfg.extend(Store::clean(body));
    match build_plan(app, &cfg) {
        Err(e) => json!({"ok": false, "title": e.title, "error": e.msg}),
        Ok(p) => {
            let total = count_names(&p);
            let mut out = json!({"ok": true, "total": num(total), "eta": total * p.delay, "examples": names::sample_names(&p, 8, 20000)});
            if let Some((bases, made)) = p.built {
                out["built"] = json!({"bases": bases, "names": made});
            } else if let Some(w) = &p.words {
                out["pool"] = json!(w.len());
            }
            out
        }
    }
}

/// The scan, dictionary, favourite and preset requests. None = not one of these paths.
pub fn handle(path: &str, body: &Map<String, Value>, app: &Shared) -> Option<Result<Value, PlanError>> {
    let sc = &app.scan;
    let ok = || Ok(json!({"ok": true}));
    Some(match path {
        "/api/estimate" => Ok(estimate(app, body)),
        "/api/start" => (|| {
            if let Some(Value::Object(st)) = body.get("settings") {
                app.store.patch(Store::clean(st));
            }
            let list = match body.get("names") {
                Some(v) if !v.is_null() => {
                    let (names, _) = names::parse_name_list(&as_text(v));
                    if names.is_empty() {
                        return Err(plan_err("Check names", "No valid names in the list (2-32 characters: a-z, 0-9, _ and .)."));
                    }
                    Some(names)
                }
                _ if body.get("retry").map(truthy).unwrap_or(false) => {
                    let mut seen = HashSet::new();
                    let names: Vec<String> = guard(&sc.st).error_names.iter().filter(|n| seen.insert(n.to_string())).cloned().collect();
                    if names.is_empty() {
                        return Err(plan_err("Retry errors", "There are no names with errors to retry."));
                    }
                    Some(names)
                }
                _ => None,
            };
            start(app, list)
        })(),
        "/api/stop" => {
            sc.stop.store(true, SeqCst);
            sc.pause.store(false, SeqCst);
            if sc.running() {
                let mut st = guard(&sc.st);
                (st.status, st.status_kind) = ("Stopping".into(), "warn".into());
            }
            ok()
        }
        "/api/pause" => {
            if sc.running() {
                let now = !sc.pause.load(SeqCst);
                sc.pause.store(now, SeqCst);
                if now { sc.add_log("Paused", "warn") } else { sc.add_log("Resumed", "info") }
            }
            ok()
        }
        "/api/clear_log" => {
            guard(&sc.st).log.clear();
            ok()
        }
        "/api/clear_found" => {
            guard(&sc.st).found.clear();
            ok()
        }
        "/api/restore_found" => {                  // undo for Clear on the Available list
            let names: Vec<String> = body.get("names").and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
            let mut st = guard(&sc.st);
            for n in names {
                if !st.found.contains(&n) {
                    st.found.push(n);
                }
            }
            drop(st);
            ok()
        }
        "/api/forget_history" => {
            let _ = fs::remove_file(&app.store.paths.checked);
            Ok(json!({"ok": true, "history": 0}))
        }
        "/api/favourite" => (|| {
            let name = body.get("name").map(as_text).unwrap_or_default().trim().to_lowercase();
            if name.is_empty() {
                return Err(plan_err("Favourite", "No name given."));
            }
            let mut favs: Vec<String> = app.store.load().get("favourites").and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
            let on = body.get("on").map(truthy).unwrap_or(false);
            if on && !favs.contains(&name) {
                favs.push(name);
            } else if !on {
                favs.retain(|f| *f != name);
            }
            favs.truncate(2000);
            app.store.patch(obj(json!({"favourites": favs})));
            Ok(json!({"ok": true, "favourites": favs}))
        })(),
        "/api/dict/use" => (|| {
            let code = body.get("code").map(as_text).unwrap_or_default();
            if code.is_empty() {
                app.store.patch(obj(json!({"dict_lang": "", "dict_file": ""})));
                set_dict_msg(app, "Dictionary is off: every combination will be checked.".into(), "muted");
                return ok();
            }
            if !LANGUAGES.iter().any(|(_, c)| *c == code) {
                return Err(plan_err("Dictionary", "Unknown language."));
            }
            if dict_path(&app.store, &code).is_file() {
                app.store.patch(obj(json!({"dict_lang": code, "dict_file": ""})));
                match dict_words(app, &app.store.merged()) {
                    Ok(w) => set_dict_msg(app, format!("{}: {} usable words.", lang_name(&code), commas(w.len() as u64)), "ok"),
                    Err(e) => set_dict_msg(app, e, "err"),
                }
                return ok();
            }
            if guard(&sc.downloading).insert(code.clone()) {
                set_dict_msg(app, format!("Downloading {}...", lang_name(&code)), "info");
                let a = app.clone();
                std::thread::spawn(move || download_dict(a, code));
            }
            Ok(json!({"ok": true, "downloading": true}))
        })(),
        "/api/dict/custom" => (|| {
            let text = body.get("text").map(as_text).unwrap_or_default();
            let given = body.get("filename").map(as_text).filter(|f| !f.is_empty()).unwrap_or_else(|| "custom.txt".into());
            let base = given.rsplit(['/', '\\']).next().unwrap_or("");
            let fname: String = base.chars().map(|c| if c.is_ascii_alphanumeric() || "_.-".contains(c) { c } else { '_' }).take(60).collect();
            let n = names::parse_wordlist(&text, false).len();
            if n == 0 {
                return Err(plan_err("Dictionary", "No usable words found. Use one word per line (letters a-z, digits, _ and .)."));
            }
            let dest = app.store.paths.dicts.join(format!("custom_{fname}"));
            fs::create_dir_all(&app.store.paths.dicts).and_then(|_| fs::write(&dest, &text))
                .map_err(|e| plan_err("Dictionary", format!("Couldn't save the list: {e}")))?;
            *guard(&sc.dict_cache) = None;                // the file may have the same name as before
            app.store.patch(obj(json!({"dict_lang": "file", "dict_file": dest.to_string_lossy()})));
            set_dict_msg(app, format!("Custom list loaded: {} usable words.", commas(n as u64)), "ok");
            ok()
        })(),
        "/api/describe" => (|| {
            let text: String = body.get("text").map(as_text).unwrap_or_default().chars().take(300).collect();
            let (seeds, words, offline) = described_words(&text)?;
            let dest = app.store.paths.dicts.join("custom_described_words.txt");
            fs::create_dir_all(&app.store.paths.dicts).and_then(|_| fs::write(&dest, words.join("\n") + "\n"))
                .map_err(|e| plan_err("Describe", format!("Couldn't save the words: {e}")))?;
            *guard(&sc.dict_cache) = None;                // same file name, new words
            app.store.patch(obj(json!({"dict_lang": "file", "dict_file": dest.to_string_lossy(), "describe": text})));
            let cfg = app.store.merged();
            let (lo, hi) = match (s(&cfg, "min").trim().parse::<usize>(), s(&cfg, "max").trim().parse::<usize>()) {
                (Ok(a), Ok(b)) => (a, b),
                _ => (2, 32),
            };
            let fit = words.iter().filter(|w| (lo..=hi).contains(&w.len())).count();
            set_dict_msg(app, format!("Described words: {} words related to {}.", commas(words.len() as u64), seeds.join(", ")), "ok");
            Ok(json!({"ok": true, "count": words.len(), "fit": fit, "lo": lo, "hi": hi,
                      "words": &words[..words.len().min(60)], "offline": offline}))
        })(),
        "/api/presets/save" => (|| {
            let name: String = body.get("name").map(as_text).unwrap_or_default().trim().chars().take(40).collect();
            if name.is_empty() {
                return Err(plan_err("Presets", "Type a name for the preset."));
            }
            let cfg = app.store.merged();
            let mut presets = cfg["presets"].as_object().cloned().unwrap_or_default();
            if !presets.contains_key(&name) && presets.len() >= MAX_PRESETS {
                return Err(plan_err("Presets", format!("You can keep up to {MAX_PRESETS} presets. Delete one first.")));
            }
            let mut saved: Map<String, Value> = SEARCH_KEYS.iter().map(|k| (k.to_string(), cfg[*k].clone())).collect();
            if let Some(label) = body.get("account_label").and_then(Value::as_str).filter(|l| !l.is_empty()) {
                saved.insert("account_label".into(), json!(label));   // which saved account to switch to on load
            }
            presets.insert(name.clone(), Value::Object(saved));      // only what the Search tab shows
            app.store.patch(obj(json!({"presets": presets})));
            Ok(json!({"ok": true, "msg": format!("Saved preset '{name}'")}))
        })(),
        "/api/presets/load" | "/api/presets/delete" => (|| {
            let name = body.get("name").map(as_text).unwrap_or_default();
            let mut presets = app.store.merged()["presets"].as_object().cloned().unwrap_or_default();
            let Some(Value::Object(saved)) = presets.get(&name).cloned() else {
                return Err(plan_err("Presets", "That preset no longer exists."));
            };
            if path.ends_with("load") {
                let account_label = saved.get("account_label").and_then(Value::as_str).map(String::from);
                let p: Map<String, Value> = saved.into_iter().filter(|(k, _)| SEARCH_KEYS.contains(&k.as_str())).collect();
                let mut ch = Store::clean(&p);
                for k in ["dict_lang", "dict_file"] {
                    if let Some(Value::String(v)) = p.get(k) {
                        ch.insert(k.into(), Value::String(v.clone()));
                    }
                }
                app.store.patch(ch);
                if let Some(label) = account_label {
                    let mut sec = app.secrets.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(i) = sec.accounts.iter().position(|a| a.label == label) {
                        sec.token = sec.accounts[i].token.clone();
                        sec.save(&app.store);
                    }
                }
                return Ok(json!({"ok": true, "msg": format!("Loaded preset '{name}'")}));
            }
            presets.remove(&name);
            app.store.patch(obj(json!({"presets": presets})));
            Ok(json!({"ok": true, "msg": format!("Deleted preset '{name}'")}))
        })(),
        _ => return None,
    })
}
