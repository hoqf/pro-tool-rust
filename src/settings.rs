//! Settings: dsv_settings.json in the data folder, the same file and keys the Python version uses.

use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const THEME_VERSION: i64 = 2;

/// The data folder and the files in it.
pub struct Paths {
    pub dir: PathBuf,
    pub settings: PathBuf,
    pub results: PathBuf,
    pub checked: PathBuf,
    pub dicts: PathBuf,
    pub graveyard: PathBuf,
    pub rbx_results: PathBuf,
    pub rbx_checked: PathBuf,
    pub mc_results: PathBuf,
    pub mc_checked: PathBuf,
    pub tt_results: PathBuf,
    pub tt_checked: PathBuf,
    pub rt_results: PathBuf,
    pub rt_checked: PathBuf,
    pub xb_results: PathBuf,
    pub xb_checked: PathBuf,
    pub ps_results: PathBuf,
    pub ps_checked: PathBuf,
    pub x_results: PathBuf,
    pub x_checked: PathBuf,
    pub dv_results: PathBuf,
    pub dv_checked: PathBuf,
    pub rc_results: PathBuf,
    pub rc_checked: PathBuf,
}

impl Paths {
    pub fn new(dir: &Path) -> Paths {
        let _ = fs::create_dir_all(dir);
        let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());   // not canonicalize: no \\?\ prefix
        Paths {
            settings: dir.join("dsv_settings.json"),
            results: dir.join("available_usernames.txt"),
            checked: dir.join("dsv_checked.txt"),
            dicts: dir.join("dictionaries"),
            graveyard: dir.join("graveyard.jsonl"),
            rbx_results: dir.join("roblox_usernames.txt"),
            rbx_checked: dir.join("roblox_checked.txt"),
            mc_results: dir.join("minecraft_usernames.txt"),
            mc_checked: dir.join("minecraft_checked.txt"),
            tt_results: dir.join("tiktok_usernames.txt"),
            tt_checked: dir.join("tiktok_checked.txt"),
            rt_results: dir.join("riot_ids.txt"),
            rt_checked: dir.join("riot_checked.txt"),
            xb_results: dir.join("xbox_gamertags.txt"),
            xb_checked: dir.join("xbox_checked.txt"),
            ps_results: dir.join("psn_online_ids.txt"),
            ps_checked: dir.join("psn_checked.txt"),
            x_results: dir.join("x_usernames.txt"),
            x_checked: dir.join("x_checked.txt"),
            dv_results: dir.join("discord_vanity_codes.txt"),
            dv_checked: dir.join("discord_vanity_checked.txt"),
            rc_results: dir.join("roblox_communities.txt"),
            rc_checked: dir.join("roblox_communities_checked.txt"),
            dir,
        }
    }
}

pub fn defaults() -> Map<String, Value> {
    let v = json!({
        "min": "4", "max": "4", "dmin": "2", "dmax": "4", "limit": "0", "break_every": "0",
        "break_secs": "30", "time_limit": "0", "stop_after": "0", "prefix": "", "suffix": "",
        "custom_chars": "", "wmin": "1", "wmax": "1", "must": "", "exclude": "",
        "letters": true, "digits": false, "underscore": false, "period": false,
        "mode": "random", "place": "any", "skip_known": true, "log_taken": true,
        "dict_lang": "", "dict_file": "", "dict_skip_caps": true,
        "hook_on": false, "hook_done": false, "hook_name": "", "hook_live": false,
        "ntfy_on": false, "ntfy_topic": "",
        "hook_names": {},
        "hook_content": "", "hook_embed": true,
        "hook_title": "Username `{username}` is available",
        "hook_desc": "Found at {time}. {count} available so far.",
        "hook_footer": "DSV GUI - based on suenerve/DSV", "hook_color": "#ff0000",
        "hook_ts": true, "remember_token": true, "results_path": "",
        "auto_switch": false, "notify": true, "sound": true, "test_mode": false,
        "describe": "", "min_rating": "0", "max_rating": "10",
        "build_on": false, "build_plain": false, "build_bases": "",
        "build_pre": "neo, pro, ultra, hyper, mega, re, un, ex, xo, lil",
        "build_suf": "er, ly, ify, ist, io, ix, os, y, ium, ism, ed, ing",
        "build_aff": "x, z, o",
        "ui": {},
        "theme": {"hue": 0.0, "sat": 1.0, "val": 1.0, "lift": 0.0, "mode": "dark"},
        "presets": {},
    });
    match v {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

/// Options the page no longer shows: pinned so older saved values can't change a scan.
pub fn web_fixed() -> Map<String, Value> {
    match json!({"prefix": "", "suffix": "", "exclude": "", "custom_chars": "", "limit": "0",
                 "break_every": "0", "time_limit": "0"}) {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

const UI_SPEC: [(&str, f64, f64); 4] = [("glass", 0.0, 2.0), ("bg", 0.0, 1.0), ("parstr", 0.0, 2.0), ("spin", 0.05, 1.0)];
const UI_BOOLS: [&str; 3] = ["parallax", "solar", "intro"];

pub struct Store {
    pub paths: Paths,
    lock: Mutex<()>,
}

impl Store {
    pub fn new(paths: Paths) -> Store {
        Store { paths, lock: Mutex::new(()) }
    }

    /// The raw file (empty if missing or unreadable).
    pub fn load(&self) -> Map<String, Value> {
        fs::read_to_string(&self.paths.settings)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| match v {
                Value::Object(m) => Some(m),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// Change some keys without touching the rest. An unreadable file is kept as .bad, not overwritten.
    pub fn patch(&self, changes: Map<String, Value>) {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let path = &self.paths.settings;
        let mut d = self.load();
        if d.is_empty() && fs::metadata(path).map(|m| m.len() > 2).unwrap_or(false) {
            let _ = fs::rename(path, path.with_extension("json.bad"));
        }
        d.extend(changes);
        let tmp = path.with_extension("json.tmp");
        if let Ok(text) = serde_json::to_string_pretty(&Value::Object(d)) {
            if fs::write(&tmp, text).is_ok() {
                let _ = fs::rename(&tmp, path);
            }
        }
    }

    /// Defaults filled in and every value checked: what the scanner and the page use.
    pub fn merged(&self) -> Map<String, Value> {
        let d = self.load();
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
        if let (None, Some(delay)) = (d.get("dmin"), d.get("delay")) {
            out.insert("dmin".into(), Value::String(as_text(delay)));
            out.insert("dmax".into(), Value::String(as_text(delay)));
        }
        fix_choice(&mut out, "mode", &["shortest", "random"], "shortest");
        fix_choice(&mut out, "place", &["any", "start", "end"], "any");
        for k in ["presets", "ui"] {
            if !out[k].is_object() {
                out.insert(k.into(), json!({}));
            }
        }
        if !out["theme"].is_object() {
            out.insert("theme".into(), defaults()["theme"].clone());
        }
        let names = hook_names(&out["hook_names"]);
        out.insert("hook_names".into(), names);
        out.extend(web_fixed());
        out
    }

    /// Keep only known, well-typed settings from the page.
    pub fn clean(body: &Map<String, Value>) -> Map<String, Value> {
        let defs = defaults();
        let fixed = web_fixed();
        let mut out = Map::new();
        for (k, def) in &defs {
            if fixed.contains_key(k) {
                continue;
            }
            let Some(v) = body.get(k) else { continue };
            match def {
                Value::String(_) if !["mode", "place", "dict_lang", "dict_file", "results_path"].contains(&k.as_str()) => {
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
        for (k, ok) in [("mode", &["shortest", "random"][..]), ("place", &["any", "start", "end"][..])] {
            if let Some(Value::String(s)) = body.get(k) {
                if ok.contains(&s.as_str()) {
                    out.insert(k.into(), Value::String(s.clone()));
                }
            }
        }
        if let Some(Value::Object(ui)) = body.get("ui") {
            let mut clean = Map::new();
            for (k, lo, hi) in UI_SPEC {
                if let Some(x) = ui.get(k).and_then(number) {
                    clean.insert(k.into(), json!(x.clamp(lo, hi)));
                }
            }
            for k in UI_BOOLS {
                if let Some(v) = ui.get(k) {
                    clean.insert(k.into(), Value::Bool(truthy(v)));
                }
            }
            out.insert("ui".into(), Value::Object(clean));
        }
        if let Some(v) = body.get("hook_names") {
            out.insert("hook_names".into(), hook_names(v));
        }
        if let Some(Value::Object(t)) = body.get("theme") {
            let hue = t.get("hue").map(|h| number(h).unwrap_or(0.0)).unwrap_or(0.0).rem_euclid(360.0);
            let mode = match t.get("mode").and_then(Value::as_str) {
                Some(m @ ("dark" | "black" | "light")) => m,
                _ => "dark",
            };
            out.insert("theme".into(), json!({"hue": hue, "sat": 1.0, "val": 1.0, "lift": 0.0,
                                               "mode": mode, "v": THEME_VERSION}));
        }
        out
    }
}

/// Webhook ID -> your name for it, checked (the IDs come from the page).
pub fn hook_names(v: &Value) -> Value {
    let mut out = Map::new();
    if let Value::Object(m) = v {
        for (k, name) in m.iter().take(50) {
            let id_ok = !k.is_empty() && k.len() <= 20 && k.bytes().all(|b| b.is_ascii_digit());
            if let (true, Value::String(s)) = (id_ok, name) {
                let s: String = s.trim().chars().take(80).collect();
                if !s.is_empty() {
                    out.insert(k.clone(), Value::String(s));
                }
            }
        }
    }
    Value::Object(out)
}

fn fix_choice(m: &mut Map<String, Value>, key: &str, ok: &[&str], fallback: &str) {
    if !m.get(key).and_then(Value::as_str).map(|s| ok.contains(&s)).unwrap_or(false) {
        m.insert(key.into(), Value::String(fallback.into()));
    }
}

/// Python-style truthiness, so files written by the Python version read the same.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|x| x != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// A value as text, the way Python's str() writes numbers (2.0 stays "2.0", 2 stays "2").
pub fn as_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "True".into() } else { "False".into() },
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

pub fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
    .filter(|x: &f64| x.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("pt-settings-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Store::new(Paths::new(&dir))
    }

    #[test]
    fn defaults_fill_in_and_bad_values_are_fixed() {
        let s = temp_store("merge");
        s.patch(json!({"mode": "nope", "min": 5, "letters": 0, "delay": "3", "hook_names": {"12": " Main ", "x": "bad"}})
            .as_object().unwrap().clone());
        let m = s.merged();
        assert_eq!(m["mode"], "shortest");
        assert_eq!(m["min"], "5");
        assert_eq!(m["letters"], false);
        assert_eq!(m["dmin"], "3");
        assert_eq!(m["hook_names"], json!({"12": "Main"}));
        assert_eq!(m["prefix"], "");
    }

    #[test]
    fn clean_keeps_only_known_well_typed_keys() {
        let body = json!({"min": 6, "letters": "yes", "evil": 1, "prefix": "x", "mode": "random",
                          "ui": {"glass": 9, "parallax": 1, "other": 3}, "theme": {"hue": 400, "mode": "pink"}});
        let c = Store::clean(body.as_object().unwrap());
        assert_eq!(c["min"], "6");
        assert_eq!(c["letters"], true);
        assert!(!c.contains_key("evil") && !c.contains_key("prefix"));
        assert_eq!(c["ui"], json!({"glass": 2.0, "parallax": true}));
        assert_eq!(c["theme"]["hue"], 40.0);
        assert_eq!(c["theme"]["mode"], "dark");
    }

    #[test]
    fn unreadable_file_is_kept_aside() {
        let s = temp_store("bad");
        fs::write(&s.paths.settings, "{not json").unwrap();
        s.patch(json!({"min": "4"}).as_object().unwrap().clone());
        assert!(s.paths.settings.with_extension("json.bad").exists());
        assert_eq!(s.load()["min"], "4");
    }
}
