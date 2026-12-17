use cue_extension_sdk::prelude::{ErrorCode, ExtensionError, HttpClient, HttpResponse, err, host};
use serde::{Deserialize, Deserializer, de::DeserializeOwned};

use crate::{
    config::DoubanConfig,
    protocol::{
        ALLOWED_COOKIE_ORIGINS, LOGIN_REDIRECT_MARKER, REXXAR_BASE, SECURITY_CHALLENGE_MARKER,
    },
};

/// Deserializes a JSON string or integer into a `String` (Douban IDs and years can vary).
#[derive(Debug, Clone, Default)]
pub struct StringOrInt(pub String);

impl<'de> Deserialize<'de> for StringOrInt {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = StringOrInt;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a string or integer")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(StringOrInt(v.trim().to_owned()))
            }

            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(StringOrInt(v.trim().to_owned()))
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(StringOrInt(v.to_string()))
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(StringOrInt(v.to_string()))
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(StringOrInt(String::new()))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

/// Deserializes an optional JSON string or number into `Option<f64>`.
pub fn deserialize_opt_f64<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match val {
        Some(serde_json::Value::Number(n)) => n.as_f64(),
        Some(serde_json::Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    })
}

/// Deserializes an optional JSON string or integer into `Option<i32>`.
pub fn deserialize_opt_year<'de, D>(deserializer: D) -> Result<Option<i32>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    let raw = match val {
        Some(serde_json::Value::Number(n)) => n.as_i64().and_then(|v| i32::try_from(v).ok()),
        Some(serde_json::Value::String(s)) => {
            let t = s.trim();
            if t.len() >= 4 {
                t[..4].parse::<i32>().ok()
            } else {
                None
            }
        }
        _ => None,
    };
    Ok(raw.filter(|y| (1880..=2200).contains(y)))
}

#[derive(Debug, Deserialize)]
struct DoubanErrorEnvelope {
    #[serde(default)]
    code: Option<i64>,
    #[serde(default)]
    msg: Option<String>,
}

/// Returns `true` only when `url` is strictly on an allowed HTTPS Douban cookie origin.
pub fn is_cookie_allowed_url(url: &str) -> bool {
    ALLOWED_COOKIE_ORIGINS
        .iter()
        .any(|prefix| url.starts_with(prefix))
}

pub fn get_json<T: DeserializeOwned>(
    cfg: &DoubanConfig,
    url: &str,
    referer: &str,
    query: &[(&str, String)],
) -> Result<T, ExtensionError> {
    let resp = send_get(cfg, url, referer, query, "application/json")?;
    check_douban_response(url, &resp, false)?;
    parse_checked_json(url, &resp)
}

pub fn get_rexxar_json<T: DeserializeOwned>(
    cfg: &DoubanConfig,
    path: &str,
    referer: &str,
    query: &[(&str, String)],
) -> Result<T, ExtensionError> {
    let path = path.trim_start_matches('/');
    let url = format!("{REXXAR_BASE}/{path}");
    get_json(cfg, &url, referer, query)
}

pub(crate) fn get_subject_html(
    cfg: &DoubanConfig,
    url: &str,
) -> Result<cue_extension_sdk::html::Html, ExtensionError> {
    let response = send_get(cfg, url, crate::protocol::DESKTOP_HOST, &[], "text/html")?;
    check_douban_response(url, &response, true)?;
    let page = response.html()?;
    let title = page
        .css("title")?
        .first()
        .map(|n| n.text())
        .transpose()?
        .unwrap_or_default();
    if crate::protocol::RISK_TITLES
        .iter()
        .any(|marker| title.contains(marker))
        || !page
            .css(
                "form[action*='captcha'], #captcha_image, #captcha, iframe[src*='sec.douban.com']",
            )?
            .is_empty()
    {
        host::report_rate_limit(url, "Douban returned a verification page");
        return Err(err(ErrorCode::RateLimited, "Douban verification required"));
    }
    if title.contains(crate::protocol::LOGIN_TITLE) || !page.css("form[action*='passport/login'], input[type=password], iframe[src*='passport/login']")?.is_empty() {
        return Err(err(ErrorCode::AuthRequired, "Douban login required"));
    }
    Ok(page)
}

fn send_get(
    cfg: &DoubanConfig,
    url: &str,
    referer: &str,
    query: &[(&str, String)],
    accept: &str,
) -> Result<HttpResponse, ExtensionError> {
    let client = HttpClient::builder()
        .default_header("Accept", accept)
        .default_header("User-Agent", cfg.effective_user_agent())
        .default_timeout_ms(15_000)
        .build();

    let mut req = client.get(url).header("Referer", referer);
    if !query.is_empty() {
        req = req.query(query);
    }
    if let Some(cookie) = cfg.effective_cookie()
        && is_cookie_allowed_url(url)
    {
        req = req.header("Cookie", cookie);
    }
    req.send()
}

fn header_value<'a>(resp: &'a HttpResponse, name: &str) -> Option<&'a str> {
    resp.headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

fn check_douban_response(
    url: &str,
    resp: &HttpResponse,
    expect_html: bool,
) -> Result<(), ExtensionError> {
    let location = header_value(resp, "location").unwrap_or("");
    if location.contains(LOGIN_REDIRECT_MARKER) {
        return Err(err(
            ErrorCode::AuthRequired,
            "Douban redirected to login; session cookie needs update",
        ));
    }
    if location.contains(SECURITY_CHALLENGE_MARKER) {
        host::report_rate_limit(url, "Douban redirected to security verification");
        return Err(err(
            ErrorCode::RateLimited,
            "Douban triggered security verification",
        ));
    }

    let body_suffix = || {
        let snippet = cue_extension_sdk::http::truncate_body(
            &resp.body,
            cue_extension_sdk::http::HTTP_ERROR_BODY_MAX_CHARS,
        );
        if snippet.is_empty() {
            String::new()
        } else {
            format!(": {snippet}")
        }
    };

    match resp.status {
        200..=299 => {}
        401 => {
            return Err(err(
                ErrorCode::AuthRequired,
                format!("Douban authentication required (HTTP 401){}", body_suffix()),
            ));
        }
        403 | 418 | 429 => {
            // Do not call `host::report_rate_limit` here: HTTP 403/418/429 are already
            // configured in `circuit-breaker-statuses`, so the host middleware has already
            // recorded the trip once. Calling it again would double-escalate the cooldown.
            return Err(err(
                ErrorCode::RateLimited,
                format!(
                    "Douban rate or risk limited (HTTP {}){}",
                    resp.status,
                    body_suffix()
                ),
            ));
        }
        404 => {
            return Err(err(
                ErrorCode::NotFound,
                format!("Douban resource not found (HTTP 404){}", body_suffix()),
            ));
        }
        301 | 302 | 303 | 307 | 308 => {
            return Err(err(
                ErrorCode::Network,
                format!(
                    "Douban unexpected redirect (HTTP {}){}",
                    resp.status,
                    body_suffix()
                ),
            ));
        }
        other => {
            return Err(err(
                ErrorCode::Network,
                format!("Douban upstream error (HTTP {other}){}", body_suffix()),
            ));
        }
    }

    let content_type = header_value(resp, "content-type").unwrap_or("");
    let body_trimmed = trim_leading_ascii_whitespace(&resp.body);
    let looks_html = content_type.to_ascii_lowercase().contains("text/html")
        || body_trimmed.starts_with(b"<!DOCTYPE")
        || body_trimmed.starts_with(b"<!doctype")
        || body_trimmed.starts_with(b"<html");

    if looks_html || expect_html {
        let preview = String::from_utf8_lossy(&resp.body[..resp.body.len().min(4096)]);
        if preview.contains(SECURITY_CHALLENGE_MARKER) {
            host::report_rate_limit(url, "Douban returned security challenge HTML");
            return Err(err(
                ErrorCode::RateLimited,
                "Douban returned security verification page",
            ));
        }
        if expect_html {
            return Ok(());
        }
        return Err(err(
            ErrorCode::AuthRequired,
            "Douban returned HTML login or challenge page instead of JSON",
        ));
    }

    Ok(())
}

fn parse_checked_json<T: DeserializeOwned>(
    url: &str,
    resp: &HttpResponse,
) -> Result<T, ExtensionError> {
    if let Ok(env) = serde_json::from_slice::<DoubanErrorEnvelope>(&resp.body) {
        let message = env.msg.as_deref().unwrap_or_default();
        if env.code == Some(401)
            || message.contains(LOGIN_REDIRECT_MARKER)
            || message.contains(crate::protocol::LOGIN_TITLE)
            || matches!(
                message,
                "login_required" | "unauthorized" | "authentication_required"
            )
        {
            return Err(err(ErrorCode::AuthRequired, "Douban login required"));
        }
        if matches!(env.code, Some(403 | 418 | 429))
            || crate::protocol::RISK_TITLES
                .iter()
                .any(|marker| message.contains(marker))
            || matches!(
                message,
                "rate_limit_exceeded" | "too_many_requests" | "forbidden"
            )
        {
            host::report_rate_limit(url, "Douban JSON reported rate limiting");
            return Err(err(ErrorCode::RateLimited, "Douban rate or risk limited"));
        }
        if env.code == Some(404)
            || env
                .msg
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("traversal_error"))
        {
            return Err(err(
                ErrorCode::NotFound,
                "Douban subject not found (traversal_error)",
            ));
        }
        if let Some(msg) = env.msg.as_deref()
            && msg.contains(SECURITY_CHALLENGE_MARKER)
        {
            host::report_rate_limit(url, "Douban JSON reported security challenge");
            return Err(err(
                ErrorCode::RateLimited,
                "Douban requested security verification",
            ));
        }
    }

    serde_json::from_slice::<T>(&resp.body).map_err(|e| {
        let snippet = cue_extension_sdk::http::truncate_body(
            &resp.body,
            cue_extension_sdk::http::HTTP_ERROR_BODY_MAX_CHARS,
        );
        err(
            ErrorCode::Network,
            format!(
                "Douban HTTP {} invalid JSON structure ({e}): {snippet}",
                resp.status
            ),
        )
    })
}

fn trim_leading_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let idx = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    &bytes[idx..]
}
