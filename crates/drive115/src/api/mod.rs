//! Shared HTTP helpers, WAF cookie persistence, Set-Cookie merging, and 115 error classification.

pub mod cookie;
pub mod open;
pub mod qr;
pub mod validate;

use std::collections::BTreeMap;

use cue_extension_sdk::{
    http::HttpClient,
    prelude::{
        ErrorCode, ExtensionError, Header, HttpResponse, err, host, kv_get_json, kv_set_json, t,
    },
};
use serde_json::Value;

pub use cue_extension_sdk::http::{form_encode, url_encode};

const KV_WAF_COOKIES_KEY: &str = "waf.cookies.v1";
const AUTH_COOKIE_NAMES: &[&str] = &["UID", "CID", "SEID", "KID"];

pub fn http_request_json(
    method: &str,
    url: &str,
    headers: Vec<Header>,
    body: Option<Vec<u8>>,
    timeout_ms: Option<u32>,
) -> Result<(Value, HttpResponse), ExtensionError> {
    http_request_json_grouped(method, url, headers, body, timeout_ms, None)
}

pub fn http_request_json_grouped(
    method: &str,
    url: &str,
    headers: Vec<Header>,
    body: Option<Vec<u8>>,
    timeout_ms: Option<u32>,
    rate_group: Option<&str>,
) -> Result<(Value, HttpResponse), ExtensionError> {
    let client = HttpClient::new();
    let mut req = client.request(method, url);
    if let Some(group) = rate_group {
        req = req.rate_group(group);
    }
    if let Some(ms) = timeout_ms {
        req = req.timeout_ms(ms);
    }
    for h in headers {
        req = req.header(h.name, h.value);
    }
    if let Some(bytes) = body {
        req = req.body(bytes);
    }

    let resp = req.send()?;
    persist_waf_cookies(&resp.headers);

    if resp.status == 405 || resp.status == 429 {
        return Err(err(ErrorCode::RateLimited, t!("error.rate_limited")));
    }
    if is_waf_challenge_body(&resp.body) {
        host::report_rate_limit(url, "WAF challenge HTML response");
        return Err(err(ErrorCode::RateLimited, t!("error.rate_limited")));
    }
    if resp.status == 401 || resp.status == 403 {
        return Err(err(ErrorCode::AuthRequired, t!("error.auth_expired")));
    }
    if resp.status >= 500 {
        return Err(err(
            ErrorCode::Network,
            t!("error.api_failed", detail = format!("HTTP {}", resp.status)),
        ));
    }
    let val: Value = serde_json::from_slice(&resp.body).map_err(|e| {
        let preview = String::from_utf8_lossy(&resp.body);
        let snippet: String = preview.chars().take(160).collect();
        err(
            ErrorCode::Network,
            t!(
                "error.api_failed",
                detail = format!("HTTP {} invalid JSON ({e}): {snippet}", resp.status)
            ),
        )
    })?;
    Ok((val, resp))
}

fn is_waf_challenge_body(body: &[u8]) -> bool {
    let sample_len = body.len().min(512);
    let trimmed = String::from_utf8_lossy(&body[..sample_len])
        .trim_start()
        .to_ascii_lowercase();
    trimmed.starts_with("<!doctype")
        || trimmed.starts_with("<html")
        || trimmed.contains("data-spm")
        || trimmed.contains("punish")
}

/// Persists non-auth WAF/session cookies (`acw_tc`, `acw_sc__v2`, `115_lang`, etc.) returned by
/// 115 APIs into `ext_kv` so subsequent requests keep sticky Aliyun WAF affinity.
pub fn persist_waf_cookies(headers: &[Header]) {
    let mut updates: Vec<(String, String)> = Vec::new();
    for Header { name, value } in headers {
        if name.eq_ignore_ascii_case("set-cookie")
            && let Some(first) = value.split(';').next()
            && let Some((k, v)) = first.trim().split_once('=')
        {
            let key = k.trim();
            let val = v.trim();
            if key.is_empty()
                || val.is_empty()
                || AUTH_COOKIE_NAMES
                    .iter()
                    .any(|auth| auth.eq_ignore_ascii_case(key))
            {
                continue;
            }
            updates.push((key.to_owned(), val.to_owned()));
        }
    }
    if updates.is_empty() {
        return;
    }
    let mut stored: BTreeMap<String, String> =
        kv_get_json(KV_WAF_COOKIES_KEY).unwrap_or_default();
    let mut changed = false;
    for (k, v) in updates {
        if stored.get(&k).map(String::as_str) != Some(v.as_str()) {
            stored.insert(k, v);
            changed = true;
        }
    }
    if changed {
        let _ = kv_set_json(KV_WAF_COOKIES_KEY, &stored);
    }
}

/// Merges persisted WAF session cookies into the user's configured 115 cookie without
/// ever overriding explicit auth cookies from config.
pub fn apply_persisted_waf_cookies(base_cookie: &str) -> String {
    let Some(stored) = kv_get_json::<BTreeMap<String, String>>(KV_WAF_COOKIES_KEY) else {
        return base_cookie.to_owned();
    };
    if stored.is_empty() {
        return base_cookie.to_owned();
    }
    let mut map: BTreeMap<String, String> = stored;
    for part in base_cookie.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() && !val.is_empty() {
                map.insert(key.to_owned(), val.to_owned());
            }
        }
    }
    map.into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Merges any `Set-Cookie` headers from a 115 response into an existing Cookie header string.
///
/// Critical for `proapi.115.com/app/chrome/downurl`, which returns CDN session cookies
/// (`acw_tc`, `115_lang`, etc.) that must be sent when downloading from `*.115cdn.net`.
pub fn merge_set_cookies(base_cookie: &str, headers: &[Header]) -> String {
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    for part in base_cookie.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() && !val.is_empty() {
                map.insert(key.to_owned(), val.to_owned());
            }
        }
    }
    for Header { name, value } in headers {
        if name.eq_ignore_ascii_case("set-cookie")
            && let Some(first) = value.split(';').next()
            && let Some((k, v)) = first.trim().split_once('=')
        {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() && !val.is_empty() {
                map.insert(key.to_owned(), val.to_owned());
            }
        }
    }
    map.into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Inspects a 115 JSON response for known error patterns (`state: false`, `errno`, `errNo`, `code`),
/// classifies them into Cue `ErrorCode` values, and reports business-level rate limits back to
/// the host's persistent HTTP circuit breaker for `url`.
pub fn check_115_response_at(url: &str, val: &Value) -> Result<(), ExtensionError> {
    let res = check_115_response_inner(val);
    if let Err((ref err, ref reason)) = res
        && err.code == ErrorCode::RateLimited
    {
        host::report_rate_limit(url, reason);
    }
    res.map_err(|(err, _)| err)
}

fn check_115_response_inner(val: &Value) -> Result<(), (ExtensionError, String)> {
    let state_ok = match val.get("state") {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => s == "1" || s.eq_ignore_ascii_case("true"),
        _ => true,
    };

    let errno = val
        .get("errno")
        .or_else(|| val.get("errNo"))
        .or_else(|| val.get("err_no"))
        .or_else(|| val.get("code"))
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        })
        .unwrap_or(0);

    if state_ok && errno == 0 {
        return Ok(());
    }
    // Some Open API responses return `state: true, code: 0` or `code: 200` on success.
    if state_ok && errno == 200 {
        return Ok(());
    }

    let raw_msg = val
        .get("error")
        .or_else(|| val.get("error_msg"))
        .or_else(|| val.get("message"))
        .or_else(|| val.get("msg"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    let reason = if raw_msg.is_empty() {
        format!("115 errno={errno}")
    } else if errno != 0 {
        format!("115 errno={errno}: {raw_msg}")
    } else {
        format!("115 error: {raw_msg}")
    };
    Err((classify_115_error(errno, raw_msg), reason))
}

pub fn is_rate_limit_signal(errno: i64, raw_msg: &str) -> bool {
    let lower = raw_msg.to_ascii_lowercase();
    matches!(errno, 911 | 405 | 429 | 40140130 | 770004 | 990009)
        || raw_msg.contains("频繁")
        || raw_msg.contains("风控")
        || raw_msg.contains("验证")
        || raw_msg.contains("访问上限")
        || raw_msg.contains("访问被阻断")
        || raw_msg.contains("达到上限")
        || raw_msg.contains("请稍后再试")
        || raw_msg.contains("请求过多")
        || lower.contains("too many requests")
        || lower.contains("rate limit")
}

pub fn classify_115_error(errno: i64, raw_msg: &str) -> ExtensionError {
    // Auth / session expiry codes across 115 Web & Open APIs:
    // 99 / 990001: not logged in / invalid cookie
    // 40140100..=40140129: Open OAuth invalid/expired token
    if matches!(errno, 99 | 990001 | 401 | 40140100..=40140129)
        || raw_msg.contains("重新登录")
        || raw_msg.contains("登录失效")
        || raw_msg.to_ascii_lowercase().contains("access_token")
    {
        return err(ErrorCode::AuthRequired, t!("error.auth_expired"));
    }

    // Risk control / captcha / rate limiting:
    // 911: risk verification required
    // 405 / 429 / 40140130 / 770004 / 990009: too many requests / quota limit
    if is_rate_limit_signal(errno, raw_msg) {
        return err(ErrorCode::RateLimited, t!("error.rate_limited"));
    }

    // Already exists (e.g. mkdir duplicate folder name: 20004 / 20022)
    if matches!(errno, 20004 | 20022 | 50002) || raw_msg.contains("已存在") {
        let detail = if raw_msg.is_empty() {
            format!("errno={errno}")
        } else {
            raw_msg.to_owned()
        };
        return err(ErrorCode::AlreadyExists, detail);
    }

    // Not found (e.g. 20018 / 50003 / 70005 / 990002)
    if matches!(errno, 20018 | 50003 | 70005 | 990002)
        || raw_msg.contains("不存在")
        || raw_msg.contains("已删除")
    {
        let detail = if raw_msg.is_empty() {
            format!("errno={errno}")
        } else {
            raw_msg.to_owned()
        };
        return err(ErrorCode::NotFound, detail);
    }

    let detail = if raw_msg.is_empty() {
        format!("errno={errno}")
    } else if errno != 0 {
        format!("{raw_msg} (errno={errno})")
    } else {
        raw_msg.to_owned()
    };
    err(ErrorCode::Internal, t!("error.api_failed", detail = detail))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_set_cookie_headers_into_existing_cookie() {
        let headers = vec![
            Header {
                name: "Set-Cookie".to_owned(),
                value: "acw_tc=abc123; Path=/; HttpOnly".to_owned(),
            },
            Header {
                name: "set-cookie".to_owned(),
                value: "SEID=newseid; Domain=.115.com".to_owned(),
            },
        ];
        let merged = merge_set_cookies("UID=1; CID=2; SEID=old", &headers);
        assert!(merged.contains("UID=1"));
        assert!(merged.contains("CID=2"));
        assert!(merged.contains("SEID=newseid"));
        assert!(merged.contains("acw_tc=abc123"));
        assert!(!merged.contains("SEID=old"));
    }

    #[test]
    fn url_encode_encodes_spaces_and_unicode() {
        assert_eq!(url_encode("/电影/2024 test"), "%2F%E7%94%B5%E5%BD%B1%2F2024%20test");
    }

    #[test]
    fn detects_aliyun_waf_html_challenge() {
        let body = br#"<!doctypehtml><html lang="zh-cn"><meta name="data-spm"content="a3c0e">"#;
        assert!(is_waf_challenge_body(body));
        assert!(!is_waf_challenge_body(br#"{"state":true,"data":[]}"#));
    }

    #[test]
    fn detects_115_business_rate_limit_signals() {
        assert!(is_rate_limit_signal(770004, ""));
        assert!(is_rate_limit_signal(911, ""));
        assert!(is_rate_limit_signal(0, "已达到访问上限，请稍后再试"));
        assert!(is_rate_limit_signal(0, "当前访问被阻断"));
        assert!(!is_rate_limit_signal(20018, "目录不存在"));
    }
}
