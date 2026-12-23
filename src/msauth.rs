//! Signing in with a Microsoft account to get an Xbox Live token - the only way to check whether
//! a gamertag is taken, since Xbox has no public "is this available" endpoint. Uses the same
//! public OAuth client ID every open-source Minecraft/Xbox tool uses (Mojang's own Minecraft
//! launcher client - Xbox Live scopes aren't available to a normal self-registered Azure app),
//! via the legacy live.com flow: sign in -> auth code -> Microsoft token -> Xbox user token ->
//! XSTS token. The XSTS token lasts about a day; the Microsoft refresh token (stored encrypted)
//! renews the whole chain afterwards without asking the user to sign in again.

use serde_json::{json, Value};
use std::time::Duration;

const CLIENT_ID: &str = "00000000402b5328";
const REDIRECT_URI: &str = "https://login.live.com/oauth20_desktop.srf";
const SCOPE: &str = "service::user.auth.xboxlive.com::MBI_SSL";

pub fn authorize_url() -> String {
    format!("https://login.live.com/oauth20_authorize.srf?client_id={CLIENT_ID}&response_type=code&redirect_uri={}&scope={}&display=touch&locale=en",
            urlencode(REDIRECT_URI), urlencode(SCOPE))
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn urldecode(s: &str) -> String {
    let b = s.bytes().collect::<Vec<_>>();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(byte) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Pulls `code=...` out of the blank redirect page's URL, percent-decoded (the raw URL still has
/// it escaped, and re-escaping an already-escaped code when it's sent back is what makes Microsoft
/// reject it as invalid). None if it isn't there (cancelled, or Microsoft sent back an error instead).
pub fn extract_code(url: &str) -> Option<String> {
    if !url.starts_with(REDIRECT_URI) {
        return None;
    }
    url.split('?').nth(1)?.split('&').find_map(|p| p.strip_prefix("code=").map(urldecode))
}

fn form(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(k, v)| format!("{k}={}", urlencode(v))).collect::<Vec<_>>().join("&")
}

fn post(url: &str, content_type: &str, body: &str) -> Result<(u16, String), String> {
    let mut r = crate::accounts::agent().post(url).content_type(content_type).config()
        .timeout_global(Some(Duration::from_secs(15))).http_status_as_error(false).build()
        .send(body).map_err(|e| format!("network error: {e}"))?;
    let status = r.status().as_u16();
    Ok((status, r.body_mut().with_config().limit(1 << 20).read_to_string().unwrap_or_default()))
}

/// Exchanges either an authorization code or a refresh token for a fresh (access_token, refresh_token).
fn ms_token(grant: &str, value: &str) -> Result<(String, String), String> {
    let body = if grant == "authorization_code" {
        form(&[("client_id", CLIENT_ID), ("code", value), ("grant_type", grant), ("redirect_uri", REDIRECT_URI), ("scope", SCOPE)])
    } else {
        form(&[("client_id", CLIENT_ID), ("refresh_token", value), ("grant_type", grant), ("redirect_uri", REDIRECT_URI), ("scope", SCOPE)])
    };
    let (status, text) = post("https://login.live.com/oauth20_token.srf", "application/x-www-form-urlencoded", &body)?;
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if status != 200 {
        return Err(format!("Microsoft sign-in failed: {}", v.get("error_description").or(v.get("error")).map(|e| e.to_string()).unwrap_or(format!("HTTP {status}"))));
    }
    let access = v["access_token"].as_str().ok_or("no access token in Microsoft's response")?.to_string();
    let refresh = v["refresh_token"].as_str().ok_or("no refresh token in Microsoft's response")?.to_string();
    Ok((access, refresh))
}

struct XblToken {
    token: String,
    uhs: String,
}

fn xbl_call(url: &str, body: &Value) -> Result<XblToken, String> {
    let (status, text) = post(url, "application/json", &body.to_string())?;
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if status != 200 {
        let xerr = v.get("XErr").map(|x| x.to_string()).unwrap_or_default();
        if xerr.contains("2148916233") {
            return Err("This Microsoft account has no Xbox profile. Create one at xbox.com first.".into());
        }
        if xerr.contains("2148916238") {
            return Err("This is a child account - an adult needs to add it to a family group on xbox.com first.".into());
        }
        return Err(format!("Xbox Live sign-in failed (HTTP {status})"));
    }
    let token = v["Token"].as_str().ok_or("no Xbox token in response")?.to_string();
    let uhs = v["DisplayClaims"]["xui"][0]["uhs"].as_str().ok_or("no user hash in response")?.to_string();
    Ok(XblToken { token, uhs })
}

fn finish(ms_access: String, ms_refresh: String) -> Result<Session, String> {
    let user = xbl_call("https://user.auth.xboxlive.com/user/authenticate", &json!({
        "Properties": {"AuthMethod": "RPS", "SiteName": "user.auth.xboxlive.com", "RpsTicket": format!("d={ms_access}")},
        "RelyingParty": "http://auth.xboxlive.com", "TokenType": "JWT",
    }))?;
    let xsts = xbl_call("https://xsts.auth.xboxlive.com/xsts/authorize", &json!({
        "Properties": {"SandboxId": "RETAIL", "UserTokens": [user.token]},
        "RelyingParty": "http://xboxlive.com", "TokenType": "JWT",
    }))?;
    Ok(Session { xsts_token: xsts.token, uhs: xsts.uhs, ms_refresh })
}

/// The whole chain, from a fresh sign-in code to a ready-to-use XSTS token + user hash.
pub fn sign_in(code: &str) -> Result<Session, String> {
    let (access, refresh) = ms_token("authorization_code", code)?;
    finish(access, refresh)
}

/// Renews the chain from a stored Microsoft refresh token, without asking the user to sign in again.
pub fn refresh(refresh_token: &str) -> Result<Session, String> {
    let (access, refresh) = ms_token("refresh_token", refresh_token)?;
    finish(access, refresh)
}

pub struct Session {
    pub xsts_token: String,
    pub uhs: String,
    pub ms_refresh: String,
}

impl Session {
    pub fn auth_header(&self) -> String {
        format!("XBL3.0 x={};{}", self.uhs, self.xsts_token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_the_code_from_a_real_redirect() {
        assert_eq!(extract_code("https://login.live.com/oauth20_desktop.srf?code=M.abc123&lc=1033"), Some("M.abc123".into()));
        assert_eq!(extract_code("https://login.live.com/oauth20_desktop.srf?code=M.C1%2Bfoo%3D%3D&lc=1033"), Some("M.C1+foo==".into()));
        assert_eq!(extract_code("https://login.live.com/oauth20_desktop.srf?error=access_denied"), None);
        assert_eq!(extract_code("https://login.live.com/oauth20_authorize.srf?display=touch"), None);
    }

    #[test]
    fn authorize_url_is_well_formed() {
        let url = authorize_url();
        assert!(url.contains("client_id=00000000402b5328"));
        assert!(url.contains("redirect_uri=https%3A%2F%2Flogin.live.com%2Foauth20_desktop.srf"));
    }
}
