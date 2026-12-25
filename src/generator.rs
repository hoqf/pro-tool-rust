//! A standalone username generator: makes candidate names from the same kind of charset/length
//! settings the scanners use, but checks nothing anywhere - it only generates and rates them.

use crate::names::{sample_names, Plan};
use crate::server::{plan_err, App, PlanError, Shared};
use crate::settings::{as_text, truthy};
use serde_json::{json, Map, Value};

fn s<'a>(cfg: &'a Map<String, Value>, k: &str) -> &'a str {
    cfg.get(k).and_then(Value::as_str).unwrap_or("")
}

fn b(cfg: &Map<String, Value>, k: &str) -> bool {
    cfg.get(k).map(truthy).unwrap_or(false)
}

fn defaults() -> Map<String, Value> {
    match json!({
        "min": "3", "max": "12", "letters": true, "digits": false, "underscore": false, "period": false,
        "mode": "random", "count": "50",
    }) {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

pub fn merged(app: &App) -> Map<String, Value> {
    let d = app.store.load().get("gen").and_then(Value::as_object).cloned().unwrap_or_default();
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
    let mut g = app.store.load().get("gen").and_then(Value::as_object).cloned().unwrap_or_default();
    g.extend(changes);
    let mut m = Map::new();
    m.insert("gen".into(), Value::Object(g));
    app.store.patch(m);
}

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
    if b(cfg, "period") {
        out.push(b'.');
    }
    out
}

fn build_plan(cfg: &Map<String, Value>) -> Result<(Plan, usize), PlanError> {
    let bad = || plan_err("Invalid input", "Lengths and count must be numbers.");
    let lo: i64 = s(cfg, "min").trim().parse().map_err(|_| bad())?;
    let hi: i64 = s(cfg, "max").trim().parse().map_err(|_| bad())?;
    if lo < 2 || hi > 32 || lo > hi {
        return Err(plan_err("Invalid length", "Lengths must satisfy 2 <= min <= max <= 32 (Discord's limit)."));
    }
    let chars = charset(cfg);
    if chars.is_empty() {
        return Err(plan_err("No characters", "Turn on at least one character type."));
    }
    let count: i64 = s(cfg, "count").trim().parse().map_err(|_| bad())?;
    if !(1..=500).contains(&count) {
        return Err(plan_err("Invalid count", "How many must be between 1 and 500."));
    }
    let p = Plan {
        lo: lo as usize, hi: hi as usize, tot_lo: lo as usize, tot_hi: hi as usize,
        chars, sequential: cfg["mode"].as_str() == Some("shortest"),
        wmin: 1, wmax: 1, place: "any".into(),
        ..Default::default()
    };
    Ok((p, count as usize))
}

pub fn handle(path: &str, body: &Map<String, Value>, app: &Shared) -> Option<Result<Value, PlanError>> {
    Some(match path {
        "/api/gen/settings" => {
            patch(app, clean(body));
            Ok(json!({"ok": true}))
        }
        "/api/gen/generate" => (|| {
            let cfg = merged(app);
            let (p, count) = build_plan(&cfg)?;
            let names = sample_names(&p, count, (count * 200).max(50_000));
            Ok(json!({"names": names}))
        })(),
        _ => return None,
    })
}

pub fn settings(app: &App) -> Value {
    Value::Object(merged(app))
}
