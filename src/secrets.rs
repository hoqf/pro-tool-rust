//! Tokens, saved accounts and webhook URLs. Kept here in the app, never sent back to the page in full,
//! and saved encrypted for this Windows user (DPAPI) in the same format the Python version uses.

use crate::settings::{truthy, Store};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::{json, Map, Value};

pub const MAX_ACCOUNTS: usize = 50;

#[derive(Clone, Debug, Default)]
pub struct Account {
    pub label: String,
    pub token: String,
    pub name: String,
    pub bad: bool,
    pub why: String,
    pub uid: String,
    pub avatar: String,
    pub display: String,
    pub tested: i64,
}

impl Account {
    /// The Discord profile part, checked: these values end up in picture URLs on the page.
    pub fn set_profile(&mut self, uid: &str, avatar: &str, display: &str, tested: i64) {
        self.uid = if is_snowflake(uid) { uid.into() } else { String::new() };
        self.avatar = if is_avatar_hash(avatar) { avatar.into() } else { String::new() };
        self.display = display.chars().take(40).collect();
        self.tested = tested;
    }

    fn profile_json(&self) -> Map<String, Value> {
        let v = json!({"uid": self.uid, "avatar": self.avatar, "display": self.display, "tested": self.tested});
        v.as_object().cloned().unwrap_or_default()
    }
}

pub fn is_snowflake(s: &str) -> bool {
    !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit())
}

pub fn is_avatar_hash(s: &str) -> bool {
    let h = s.strip_prefix("a_").unwrap_or(s);
    h.len() == 32 && h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Default)]
pub struct Secrets {
    pub token: String,
    pub hook: String,
    pub rbx_hook: String,
    pub mc_hook: String,
    pub tt_hook: String,
    pub rt_hook: String,
    pub riot_key: String,
    pub xb_hook: String,
    /// The Microsoft refresh token from signing in with "Sign in with Microsoft" - renews the whole
    /// Xbox Live session chain (see msauth.rs) without asking the user to sign in again.
    pub xbox_refresh: String,
    pub ps_hook: String,
    pub x_hook: String,
    pub dv_hook: String,
    /// The Claude.ai session cookie and org id, pasted in by the user - needed because checking a
    /// claude.ai handle (unlike every other app here) requires being signed in. Never sent back to the page.
    pub cl_cookie: String,
    pub cl_org: String,
    pub cl_hook: String,
    pub accounts: Vec<Account>,
    /// token -> why it stopped working (also covers a pasted token that isn't saved)
    pub bad_why: std::collections::HashMap<String, String>,
    pub alerts: Vec<Value>,
    /// token -> when it was last alerted (no repeats within a minute)
    alerted: std::collections::HashMap<String, u64>,
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn tail(t: &str) -> String {
    let n = t.chars().count();
    t.chars().skip(n.saturating_sub(4)).collect()
}

/// Still the auto-generated "Account N" - never renamed by hand, so it's fine to replace with the real username.
fn is_default_label(label: &str) -> bool {
    label.strip_prefix("Account ").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn text(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or("").to_string()
}

impl Secrets {
    pub fn load(store: &Store) -> Secrets {
        let d = store.load();
        let mut s = Secrets::default();
        if let Some(Value::String(enc)) = d.get("hook_enc") {
            s.hook = unprotect(enc).unwrap_or_default();
        }
        if let Some(Value::String(enc)) = d.get("rbx_hook_enc") {
            s.rbx_hook = unprotect(enc).unwrap_or_default();
        }
        if let Some(Value::String(enc)) = d.get("mc_hook_enc") {
            s.mc_hook = unprotect(enc).unwrap_or_default();
        }
        if let Some(Value::String(enc)) = d.get("tt_hook_enc") {
            s.tt_hook = unprotect(enc).unwrap_or_default();
        }
        if let Some(Value::String(enc)) = d.get("rt_hook_enc") {
            s.rt_hook = unprotect(enc).unwrap_or_default();
        }
        if let Some(Value::String(enc)) = d.get("riot_key_enc") {
            s.riot_key = unprotect(enc).unwrap_or_default();
        }
        if let Some(Value::String(enc)) = d.get("xb_hook_enc") {
            s.xb_hook = unprotect(enc).unwrap_or_default();
        }
        if let Some(Value::String(enc)) = d.get("xbox_refresh_enc") {
            s.xbox_refresh = unprotect(enc).unwrap_or_default();
        }
        if let Some(Value::String(enc)) = d.get("ps_hook_enc") {
            s.ps_hook = unprotect(enc).unwrap_or_default();
        }
        if let Some(Value::String(enc)) = d.get("x_hook_enc") {
            s.x_hook = unprotect(enc).unwrap_or_default();
        }
        if let Some(Value::String(enc)) = d.get("dv_hook_enc") {
            s.dv_hook = unprotect(enc).unwrap_or_default();
        }
        if let Some(Value::String(enc)) = d.get("cl_cookie_enc") {
            s.cl_cookie = unprotect(enc).unwrap_or_default();
        }
        if let Some(Value::String(enc)) = d.get("cl_org_enc") {
            s.cl_org = unprotect(enc).unwrap_or_default();
        }
        if let Some(Value::String(enc)) = d.get("cl_hook_enc") {
            s.cl_hook = unprotect(enc).unwrap_or_default();
        }
        // "remember" is on unless turned off; it isn't written to the file until changed, so the default counts too
        let remember = d.get("remember_token").map(truthy).unwrap_or(true);
        if cfg!(windows) && remember {
            if let Some(Value::String(enc)) = d.get("token_enc") {
                s.token = unprotect(enc).unwrap_or_default();
            }
            let list = d.get("accounts").and_then(Value::as_array).cloned().unwrap_or_default();
            for a in list.iter().take(MAX_ACCOUNTS) {
                let Some(tok) = a.get("enc").and_then(Value::as_str).and_then(|e| unprotect(e).ok()) else { continue };
                if tok.is_empty() {
                    continue;
                }
                let n = s.accounts.len() + 1;
                let label = text(a.get("label"));
                let mut acc = Account {
                    label: if label.is_empty() { format!("Account {n}") } else { label.chars().take(30).collect() },
                    name: text(a.get("name")).chars().take(40).collect(),
                    bad: a.get("bad").map(truthy).unwrap_or(false),
                    why: text(a.get("why")).chars().take(120).collect(),
                    token: tok,
                    ..Default::default()
                };
                let tested = a.get("tested").and_then(Value::as_i64).unwrap_or(0);
                acc.set_profile(&text(a.get("uid")), &text(a.get("avatar")), &text(a.get("display")), tested);
                if acc.bad {
                    let why = if acc.why.is_empty() { "rejected".to_string() } else { acc.why.clone() };
                    s.bad_why.insert(acc.token.clone(), why);
                }
                s.accounts.push(acc);
            }
        }
        s
    }

    pub fn save(&self, store: &Store) {
        let remember = cfg!(windows) && truthy(&store.merged()["remember_token"]);
        let mut ch = Map::new();
        let mut accounts = vec![];
        let mut token_enc = String::new();
        let hook_enc = if self.hook.is_empty() { Ok(String::new()) } else { protect(&self.hook) };
        let Ok(hook_enc) = hook_enc else { return };   // couldn't encrypt: keep what's on disk
        let rbx_hook_enc = if self.rbx_hook.is_empty() { Ok(String::new()) } else { protect(&self.rbx_hook) };
        let Ok(rbx_hook_enc) = rbx_hook_enc else { return };
        let mc_hook_enc = if self.mc_hook.is_empty() { Ok(String::new()) } else { protect(&self.mc_hook) };
        let Ok(mc_hook_enc) = mc_hook_enc else { return };
        let tt_hook_enc = if self.tt_hook.is_empty() { Ok(String::new()) } else { protect(&self.tt_hook) };
        let Ok(tt_hook_enc) = tt_hook_enc else { return };
        let rt_hook_enc = if self.rt_hook.is_empty() { Ok(String::new()) } else { protect(&self.rt_hook) };
        let Ok(rt_hook_enc) = rt_hook_enc else { return };
        let riot_key_enc = if self.riot_key.is_empty() { Ok(String::new()) } else { protect(&self.riot_key) };
        let Ok(riot_key_enc) = riot_key_enc else { return };
        let xb_hook_enc = if self.xb_hook.is_empty() { Ok(String::new()) } else { protect(&self.xb_hook) };
        let Ok(xb_hook_enc) = xb_hook_enc else { return };
        let xbox_refresh_enc = if self.xbox_refresh.is_empty() { Ok(String::new()) } else { protect(&self.xbox_refresh) };
        let Ok(xbox_refresh_enc) = xbox_refresh_enc else { return };
        let ps_hook_enc = if self.ps_hook.is_empty() { Ok(String::new()) } else { protect(&self.ps_hook) };
        let Ok(ps_hook_enc) = ps_hook_enc else { return };
        let x_hook_enc = if self.x_hook.is_empty() { Ok(String::new()) } else { protect(&self.x_hook) };
        let Ok(x_hook_enc) = x_hook_enc else { return };
        let dv_hook_enc = if self.dv_hook.is_empty() { Ok(String::new()) } else { protect(&self.dv_hook) };
        let Ok(dv_hook_enc) = dv_hook_enc else { return };
        let cl_cookie_enc = if self.cl_cookie.is_empty() { Ok(String::new()) } else { protect(&self.cl_cookie) };
        let Ok(cl_cookie_enc) = cl_cookie_enc else { return };
        let cl_org_enc = if self.cl_org.is_empty() { Ok(String::new()) } else { protect(&self.cl_org) };
        let Ok(cl_org_enc) = cl_org_enc else { return };
        let cl_hook_enc = if self.cl_hook.is_empty() { Ok(String::new()) } else { protect(&self.cl_hook) };
        let Ok(cl_hook_enc) = cl_hook_enc else { return };
        if remember {
            if !self.token.is_empty() {
                let Ok(t) = protect(&self.token) else { return };
                token_enc = t;
            }
            for a in &self.accounts {
                let Ok(enc) = protect(&a.token) else { return };
                let mut m = json!({"label": a.label, "enc": enc, "name": a.name, "bad": a.bad, "why": a.why})
                    .as_object().cloned().unwrap_or_default();
                m.extend(a.profile_json());
                accounts.push(Value::Object(m));
            }
        }
        ch.insert("hook_enc".into(), Value::String(hook_enc));
        ch.insert("rbx_hook_enc".into(), Value::String(rbx_hook_enc));
        ch.insert("mc_hook_enc".into(), Value::String(mc_hook_enc));
        ch.insert("tt_hook_enc".into(), Value::String(tt_hook_enc));
        ch.insert("rt_hook_enc".into(), Value::String(rt_hook_enc));
        ch.insert("riot_key_enc".into(), Value::String(riot_key_enc));
        ch.insert("xb_hook_enc".into(), Value::String(xb_hook_enc));
        ch.insert("xbox_refresh_enc".into(), Value::String(xbox_refresh_enc));
        ch.insert("ps_hook_enc".into(), Value::String(ps_hook_enc));
        ch.insert("x_hook_enc".into(), Value::String(x_hook_enc));
        ch.insert("dv_hook_enc".into(), Value::String(dv_hook_enc));
        ch.insert("cl_cookie_enc".into(), Value::String(cl_cookie_enc));
        ch.insert("cl_org_enc".into(), Value::String(cl_org_enc));
        ch.insert("cl_hook_enc".into(), Value::String(cl_hook_enc));
        ch.insert("token_enc".into(), Value::String(token_enc));
        ch.insert("accounts".into(), Value::Array(accounts));
        store.patch(ch);
    }

    /// A test answered: `user` is Discord's /users/@me reply (picture, ID, display name).
    pub fn note(&mut self, store: &Store, token: &str, user: &Value, bad: bool) {
        if !bad {
            self.bad_why.remove(token);                       // works again
        }
        let Some(a) = self.accounts.iter_mut().find(|a| a.token == token) else { return };
        let name = text(user.get("username"));
        if !name.is_empty() {
            if is_default_label(&a.label) {                   // never renamed by hand: keep it following the real username
                a.label = name.chars().take(30).collect();
            }
            a.name = name.chars().take(40).collect();
        }
        a.set_profile(&text(user.get("id")), &text(user.get("avatar")), &text(user.get("global_name")), now() as i64);
        a.bad = bad;
        if !bad {
            a.why.clear();
        }
        self.save(store);
    }

    /// A token stopped working: mark it (shown in yellow in the list) and raise an alert.
    pub fn flag(&mut self, store: &Store, token: &str, why: &str) {
        if token.is_empty() {
            return;
        }
        self.bad_why.insert(token.into(), why.into());
        let mut label = "Pasted token".to_string();
        for a in self.accounts.iter_mut().filter(|a| a.token == token) {
            a.bad = true;
            a.why = why.into();
            label = a.label.clone();
        }
        self.save(store);
        let t = now();
        if t.saturating_sub(*self.alerted.get(token).unwrap_or(&0)) < 60 {
            return;                                           // already alerted about this one just now
        }
        self.alerted.insert(token.into(), t);
        let last = self.alerts.last().and_then(|a| a["id"].as_u64()).unwrap_or(0);
        let id = (t * 1000).max(last + 1);
        self.alerts.push(json!({"id": id, "label": label, "tail": tail(token), "why": why}));
        crate::tray::notify("Token not working", &format!("{label} (...{}): {why}", tail(token)), true);
        let extra = self.alerts.len().saturating_sub(20);
        self.alerts.drain(..extra);
    }

    pub fn active_index(&self) -> i64 {
        if self.token.is_empty() {
            return -1;
        }
        self.accounts.iter().position(|a| a.token == self.token).map(|i| i as i64).unwrap_or(-1)
    }

    /// What the page may see: no full tokens.
    pub fn public(&self) -> Value {
        let accounts: Vec<Value> = self.accounts.iter().map(|a| {
            let mut m = json!({"label": a.label, "name": a.name, "bad": a.bad, "why": a.why, "tail": tail(&a.token)})
                .as_object().cloned().unwrap_or_default();
            m.extend(a.profile_json());
            Value::Object(m)
        }).collect();
        json!({
            "token_set": !self.token.is_empty(),
            "token_tail": tail(&self.token),
            "hook": self.hook,
            "rbx_hook": self.rbx_hook,
            "mc_hook": self.mc_hook,
            "tt_hook": self.tt_hook,
            "rt_hook": self.rt_hook,
            "riot_key_set": !self.riot_key.is_empty(),
            "riot_key_tail": tail(&self.riot_key),
            "xb_hook": self.xb_hook,
            "xbox_signed_in": !self.xbox_refresh.is_empty(),
            "ps_hook": self.ps_hook,
            "x_hook": self.x_hook,
            "dv_hook": self.dv_hook,
            "cl_connected": !self.cl_cookie.is_empty() && !self.cl_org.is_empty(),
            "cl_hook": self.cl_hook,
            "active": self.active_index(),
            "token_bad": self.bad_why.get(&self.token).cloned().unwrap_or_default(),
            "accounts": accounts,
        })
    }
}

// ------------------------------------------------------------------ encryption (DPAPI)

pub fn protect(text: &str) -> Result<String, String> {
    #[cfg(windows)]
    {
        Ok(format!("dpapi:{}", B64.encode(dpapi::encrypt(text.as_bytes())?)))
    }
    #[cfg(not(windows))]
    {
        Ok(format!("plain:{}", B64.encode(text.as_bytes())))
    }
}

pub fn unprotect(blob: &str) -> Result<String, String> {
    let (kind, payload) = blob.split_once(':').ok_or("unknown format")?;
    let raw = B64.decode(payload).map_err(|e| e.to_string())?;
    let bytes = match kind {
        #[cfg(windows)]
        "dpapi" => dpapi::decrypt(&raw)?,
        "plain" => raw,
        _ => return Err("unknown format".into()),
    };
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

#[cfg(windows)]
mod dpapi {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB};

    fn run(data: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        use std::ptr::{null, null_mut};
        // SAFETY: input points at `data`, which outlives the call; Windows allocates `out`, freed below.
        let ok = unsafe {
            if encrypt {
                CryptProtectData(&input, null(), null(), null(), null(), 0, &mut out)
            } else {
                CryptUnprotectData(&input, null_mut(), null(), null(), null(), 0, &mut out)
            }
        };
        if ok == 0 {
            return Err(if encrypt { "CryptProtectData failed" } else { "CryptUnprotectData failed" }.into());
        }
        // SAFETY: on success out.pbData holds out.cbData bytes allocated with LocalAlloc.
        let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec() };
        unsafe { LocalFree(out.pbData as _) };
        Ok(bytes)
    }

    pub fn encrypt(data: &[u8]) -> Result<Vec<u8>, String> {
        run(data, true)
    }

    pub fn decrypt(data: &[u8]) -> Result<Vec<u8>, String> {
        run(data, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_label_detection() {
        assert!(is_default_label("Account 1"));
        assert!(is_default_label("Account 42"));
        assert!(!is_default_label("Account"));
        assert!(!is_default_label("Account abc"));
        assert!(!is_default_label("My main"));
    }

    #[test]
    fn protect_round_trip() {
        let blob = protect("my.token.value").unwrap();
        assert!(blob.starts_with(if cfg!(windows) { "dpapi:" } else { "plain:" }));
        assert_eq!(unprotect(&blob).unwrap(), "my.token.value");
        assert!(unprotect("weird:abc").is_err());
    }

    #[test]
    fn profile_values_are_checked() {
        let mut a = Account::default();
        a.set_profile("123", "a_0123456789abcdef0123456789abcdef", "Name", 5);
        assert_eq!((a.uid.as_str(), a.avatar.len()), ("123", 34));
        a.set_profile("12x", "../evil", "N", 0);
        assert!(a.uid.is_empty() && a.avatar.is_empty());
    }
}
