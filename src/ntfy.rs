//! Phone push notifications for found names, via ntfy.sh: no account needed on either end - pick a
//! topic name, type it in both the app and the ntfy phone app, and a POST to https://ntfy.sh/<topic>
//! shows up as a push notification to anyone subscribed to that topic.

use crate::server::{plan_err, App, PlanError, Shared};
use crate::settings::as_text;
use serde_json::{json, Map, Value};
use std::time::Duration;

/// ntfy topic names: letters, digits, underscore, hyphen - anything else risks being misread as a path.
pub fn valid_topic(t: &str) -> bool {
    !t.is_empty() && t.len() <= 64 && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Push one found-name notification. Failures are logged, never fatal to the scan.
pub fn announce(app: &App, topic: &str, name: &str, available: u64) {
    if let Err(e) = send(topic, "Username available", &format!("{name} is available! ({available} found so far)"), "high", "tada") {
        app.scan.add_log(&format!("Phone notification failed: {e}"), "err");
    }
}

fn send(topic: &str, title: &str, body: &str, priority: &str, tags: &str) -> Result<(), String> {
    let r = crate::accounts::agent().post(format!("https://ntfy.sh/{topic}"))
        .header("Title", title).header("Priority", priority).header("Tags", tags)
        .config().timeout_global(Some(Duration::from_secs(10))).http_status_as_error(false)
        .build().send(body).map_err(|e| e.to_string())?;
    match r.status().as_u16() {
        200..=299 => Ok(()),
        code => Err(format!("ntfy.sh answered HTTP {code}")),
    }
}

/// Sends a test notification and reports how it went, for both the Discord and Roblox webhook pages.
pub fn test_send(topic: &str) -> Value {
    match send(topic, "Pro Tool", "Test notification - this is what a found name will look like.", "default", "white_check_mark") {
        Ok(()) => json!({"ok": true, "msg": "Sent. Check your phone."}),
        Err(e) => json!({"ok": false, "msg": format!("Couldn't send it: {e}")}),
    }
}

/// The /api/ntfy* requests. None = not one of these paths.
pub fn handle(path: &str, body: &Map<String, Value>, app: &Shared) -> Option<Result<Value, PlanError>> {
    if path != "/api/ntfy/test" {
        return None;
    }
    Some((|| {
        let topic = as_text(&app.store.merged()["ntfy_topic"]).trim().to_string();
        if topic.is_empty() {
            return Err(plan_err("Phone notifications", "Type a topic name first."));
        }
        if !valid_topic(&topic) {
            return Err(plan_err("Phone notifications", "Topic names can only have letters, numbers, - and _."));
        }
        let _ = body;
        Ok(test_send(&topic))
    })())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topic_validation() {
        for ok in ["found-names", "proTool_123", "a"] {
            assert!(valid_topic(ok), "{ok}");
        }
        for bad in ["", "has space", "slash/es", &"x".repeat(65)] {
            assert!(!valid_topic(bad), "{bad}");
        }
    }
}
