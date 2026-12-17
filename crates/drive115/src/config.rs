//! Configuration parsing, validation, and cookie normalization for `ext-115`.

use cue_extension_sdk::prelude::{ExtensionError, err_invalid, host, t};
use serde::Deserialize;

pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36 115Browser/27.0.5.7";
pub const DEFAULT_RECONCILE_INTERVAL_MIN: u64 = 15;
pub const DEFAULT_RECONCILE_PAGES_PER_BATCH: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    QrCookie,
    ManualCookie,
    OpenOAuth,
}

impl AuthMode {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "manual_cookie" => Self::ManualCookie,
            "open_oauth" => Self::OpenOAuth,
            _ => Self::QrCookie,
        }
    }

    pub fn is_open(self) -> bool {
        matches!(self, Self::OpenOAuth)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackMode {
    Proxy,
    Redirect,
}

impl PlaybackMode {
    pub fn parse(raw: &str) -> Self {
        if raw.trim().eq_ignore_ascii_case("redirect") {
            Self::Redirect
        } else {
            Self::Proxy
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchMode {
    Life,
    Off,
}

impl WatchMode {
    pub fn parse(raw: &str) -> Self {
        if raw.trim().eq_ignore_ascii_case("off") {
            Self::Off
        } else {
            Self::Life
        }
    }
}

/// Guest-side configuration parsed from `host::get_config()`.
/// Note: `poll_interval_sec`, `reconcile_interval_min`, and `reconcile_pages_per_batch`
/// in `schema.json` are also consumed directly by Cue's host watcher scheduler.
#[derive(Debug, Clone, Deserialize)]
pub struct Drive115Config {
    #[serde(default = "default_auth_mode")]
    pub auth_mode: String,
    #[serde(default = "default_qr_app")]
    pub qr_app: String,
    #[serde(default)]
    pub cookie: String,
    #[serde(default)]
    pub open_client_id: String,
    #[serde(default)]
    pub open_refresh_token: String,
    #[serde(default = "default_playback_mode")]
    pub playback_mode: String,
    #[serde(default = "default_watch_mode")]
    pub watch_mode: String,
    #[serde(default = "default_poll_interval_sec")]
    pub poll_interval_sec: u64,
    #[serde(default = "default_reconcile_interval_min")]
    pub reconcile_interval_min: u64,
    #[serde(default = "default_reconcile_pages_per_batch")]
    pub reconcile_pages_per_batch: u32,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default = "default_user_agent")]
    pub user_agent: String,
}

fn default_auth_mode() -> String {
    "qr_cookie".to_owned()
}

fn default_qr_app() -> String {
    "alipaymini".to_owned()
}

fn default_playback_mode() -> String {
    "proxy".to_owned()
}

fn default_watch_mode() -> String {
    "life".to_owned()
}

fn default_poll_interval_sec() -> u64 {
    60
}

fn default_reconcile_interval_min() -> u64 {
    DEFAULT_RECONCILE_INTERVAL_MIN
}

fn default_reconcile_pages_per_batch() -> u32 {
    DEFAULT_RECONCILE_PAGES_PER_BATCH
}

fn default_user_agent() -> String {
    DEFAULT_USER_AGENT.to_owned()
}

impl Default for Drive115Config {
    fn default() -> Self {
        Self {
            auth_mode: default_auth_mode(),
            qr_app: default_qr_app(),
            cookie: String::new(),
            open_client_id: String::new(),
            open_refresh_token: String::new(),
            playback_mode: default_playback_mode(),
            watch_mode: default_watch_mode(),
            poll_interval_sec: default_poll_interval_sec(),
            reconcile_interval_min: default_reconcile_interval_min(),
            reconcile_pages_per_batch: default_reconcile_pages_per_batch(),
            read_only: false,
            user_agent: default_user_agent(),
        }
    }
}

impl Drive115Config {
    pub fn load() -> Result<Self, ExtensionError> {
        let raw = host::get_config();
        if raw.trim().is_empty() {
            return Ok(Self::default());
        }
        serde_json::from_str(&raw).map_err(|e| err_invalid(format!("invalid config JSON: {e}")))
    }

    pub fn auth_mode_enum(&self) -> AuthMode {
        AuthMode::parse(&self.auth_mode)
    }

    pub fn playback_mode_enum(&self) -> PlaybackMode {
        PlaybackMode::parse(&self.playback_mode)
    }

    pub fn watch_mode_enum(&self) -> WatchMode {
        WatchMode::parse(&self.watch_mode)
    }

    pub fn effective_user_agent(&self) -> &str {
        let trimmed = self.user_agent.trim();
        if trimmed.is_empty() {
            DEFAULT_USER_AGENT
        } else {
            trimmed
        }
    }

    /// Validates and normalizes the Cookie string, ensuring UID, CID, and SEID are present.
    pub fn validated_cookie(&self) -> Result<String, ExtensionError> {
        if self.cookie.trim().is_empty() {
            return Err(err_invalid(t!("error.missing_cookie")));
        }
        normalize_cookie(&self.cookie).ok_or_else(|| err_invalid(t!("error.invalid_cookie")))
    }

    pub fn validated_open_refresh_token(&self) -> Result<String, ExtensionError> {
        let tok = self.open_refresh_token.trim();
        if tok.is_empty() {
            return Err(err_invalid(t!("error.missing_refresh_token")));
        }
        Ok(tok.to_owned())
    }
}

/// Parses a Cookie header string and extracts canonical 115 auth fields (`UID`, `CID`, `SEID`, `KID`).
/// Returns `None` if any required key (`UID`, `CID`, `SEID`) is missing.
pub fn normalize_cookie(raw: &str) -> Option<String> {
    let mut uid = None;
    let mut cid = None;
    let mut seid = None;
    let mut kid = None;
    let mut extras = Vec::new();

    for part in raw.split(';') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        if key.eq_ignore_ascii_case("UID") {
            uid = Some(val.to_owned());
        } else if key.eq_ignore_ascii_case("CID") {
            cid = Some(val.to_owned());
        } else if key.eq_ignore_ascii_case("SEID") {
            seid = Some(val.to_owned());
        } else if key.eq_ignore_ascii_case("KID") {
            kid = Some(val.to_owned());
        } else {
            extras.push(format!("{key}={val}"));
        }
    }

    let (uid, cid, seid) = (uid?, cid?, seid?);
    let mut out = vec![
        format!("UID={uid}"),
        format!("CID={cid}"),
        format!("SEID={seid}"),
    ];
    if let Some(k) = kid {
        out.push(format!("KID={k}"));
    }
    out.extend(extras);
    Some(out.join("; "))
}

/// Extracts the numeric user ID prefix from a 115 `UID` cookie value (e.g. `"123456_A1_1700..."` -> `"123456"`).
pub fn extract_uid_from_cookie(cookie: &str) -> Option<String> {
    for part in cookie.split(';') {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("UID")
        {
            let first = v.trim().split('_').next().unwrap_or("").trim();
            if !first.is_empty() {
                return Some(first.to_owned());
            }
        }
    }
    None
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut val = bytes as f64;
    let mut idx = 0usize;
    while val >= 1024.0 && idx < UNITS.len() - 1 {
        val /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes} B")
    } else if val >= 100.0 {
        format!("{val:.0} {}", UNITS[idx])
    } else {
        format!("{val:.1} {}", UNITS[idx])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_cookie_keeps_required_fields_and_optional_kid() {
        let norm = normalize_cookie("  uid=123_A1_999; foo=bar; CID=abc; SEID=xyz; KID=k1 ")
            .expect("valid cookie");
        assert_eq!(norm, "UID=123_A1_999; CID=abc; SEID=xyz; KID=k1; foo=bar");
        assert_eq!(extract_uid_from_cookie(&norm).as_deref(), Some("123"));
    }

    #[test]
    fn normalize_cookie_rejects_missing_required_keys() {
        assert!(normalize_cookie("UID=1; CID=2").is_none());
        assert!(normalize_cookie("").is_none());
    }
}
