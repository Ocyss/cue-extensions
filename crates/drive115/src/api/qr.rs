//! Stateless QR code login routes for 115 Cookie mode and 115 Open Platform PKCE Device Code flow.
//!
//! All session state is serialized into a Base64url token returned in `ActionState.session`
//! so QR login works seamlessly even before a Cue plugin instance row is created in SQLite.

use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use cue_extension_sdk::{
    RouteRequest, RouteResponse,
    prelude::{ExtensionError, Header, HttpRequest, host},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    api::{form_encode, http_request_json, url_encode},
    config::{DEFAULT_USER_AGENT, Drive115Config, normalize_cookie},
    model::{ActionImage, ActionState, json_i64, json_str},
};

const VALID_QR_APPS: &[&str] = &[
    "alipaymini",
    "wechatmini",
    "web",
    "android",
    "ios",
    "tv",
    "linux",
    "mac",
    "windows",
    "qandroid",
];

/// Short timeout for 115's long-poll QR status endpoint so WASM never stalls near the host deadline.
const QR_POLL_TIMEOUT_MS: u32 = 4_000;
const QR_EXPIRES_IN_SEC: i64 = 180;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CookieQrSession {
    app: String,
    uid: String,
    time: i64,
    sign: String,
    expires_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OpenQrSession {
    client_id: String,
    uid: String,
    time: i64,
    sign: String,
    code_verifier: String,
    expires_at: i64,
}

pub fn handle_route(req: &RouteRequest, cfg: &Drive115Config) -> Result<RouteResponse, ExtensionError> {
    let path = req.path.trim_matches('/');
    let state = match path {
        "auth/qr/start" => handle_cookie_qr_start(&req.body, cfg),
        "auth/qr/poll" => handle_cookie_qr_poll(&req.body, cfg),
        "auth/open/start" => handle_open_qr_start(&req.body, cfg),
        "auth/open/poll" => handle_open_qr_poll(&req.body, cfg),
        _ => {
            return Ok(json_response(
                404,
                &json!({ "error": format!("unknown ext-115 route: {path}") }),
            ));
        }
    };
    match state {
        Ok(action) => Ok(json_response(200, &action)),
        Err(e) => Ok(json_response(
            200,
            &ActionState {
                session: None,
                status: "error".to_owned(),
                message: Some(e.message),
                message_key: None,
                message_args: None,
                detail: None,
                detail_key: None,
                detail_args: None,
                expires_at: None,
                progress: None,
                image: None,
                poll_after_ms: None,
                patch: None,
            },
        )),
    }
}

fn handle_cookie_qr_start(body: &[u8], cfg: &Drive115Config) -> Result<ActionState, ExtensionError> {
    let input: Value = serde_json::from_slice(body).unwrap_or_else(|_| json!({}));
    let requested_app = input
        .get("qr_app")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&cfg.qr_app);
    let app = sanitize_qr_app(requested_app);

    let url = format!("https://qrcodeapi.115.com/api/1.0/{app}/1.0/token/");
    let (val, _) = http_request_json("GET", &url, default_headers(cfg), None, Some(10_000))?;
    let data = val.get("data").unwrap_or(&val);

    let uid = json_str(data, &["uid"]).ok_or_else(|| {
        cue_extension_sdk::prelude::err_internal(format!("115 QR token response missing uid: {val}"))
    })?;
    let time = json_i64(data, &["time"]).unwrap_or_else(|| host::now_ms() / 1000);
    let sign = json_str(data, &["sign"]).ok_or_else(|| {
        cue_extension_sdk::prelude::err_internal(format!("115 QR token response missing sign: {val}"))
    })?;
    let qrcode = json_str(data, &["qrcode"]).unwrap_or_else(|| {
        format!("https://115.com/scan/dg-{uid}")
    });

    let now_sec = host::now_ms() / 1000;
    let expires_at = now_sec + QR_EXPIRES_IN_SEC;
    let session = encode_session(&CookieQrSession {
        app: app.to_owned(),
        uid,
        time,
        sign,
        expires_at,
    })?;

    let mut detail_args = BTreeMap::new();
    detail_args.insert("app".to_owned(), app.to_owned());

    Ok(ActionState {
        session: Some(session),
        status: "pending".to_owned(),
        message: Some("Scan with the 115 mobile app".to_owned()),
        message_key: Some("auth.scan_prompt".to_owned()),
        message_args: None,
        detail: None,
        detail_key: Some("auth.scan_detail".to_owned()),
        detail_args: Some(detail_args),
        expires_at: Some(expires_at),
        progress: Some(15),
        image: Some(ActionImage {
            kind: "qr".to_owned(),
            value: qrcode,
            alt: Some("115 QR Login".to_owned()),
        }),
        poll_after_ms: Some(1500),
        patch: None,
    })
}

fn handle_cookie_qr_poll(body: &[u8], cfg: &Drive115Config) -> Result<ActionState, ExtensionError> {
    let input: Value = serde_json::from_slice(body).unwrap_or_else(|_| json!({}));
    let raw_session = input
        .get("session")
        .and_then(Value::as_str)
        .ok_or_else(|| cue_extension_sdk::prelude::err_invalid("missing session"))?;
    let sess: CookieQrSession = decode_session(raw_session)?;

    let now_sec = host::now_ms() / 1000;
    if now_sec >= sess.expires_at {
        return Ok(expired_state());
    }

    match poll_qr_status(&sess.uid, sess.time, &sess.sign, cfg)? {
        QrPollResult::Pending => Ok(ActionState {
            session: Some(raw_session.to_owned()),
            status: "pending".to_owned(),
            message: None,
            message_key: Some("auth.scan_prompt".to_owned()),
            message_args: None,
            detail: None,
            detail_key: None,
            detail_args: None,
            expires_at: Some(sess.expires_at),
            progress: Some(25),
            image: None,
            poll_after_ms: Some(1500),
            patch: None,
        }),
        QrPollResult::Scanned => Ok(ActionState {
            session: Some(raw_session.to_owned()),
            status: "scanned".to_owned(),
            message: None,
            message_key: Some("auth.scanned".to_owned()),
            message_args: None,
            detail: None,
            detail_key: Some("auth.scanned_detail".to_owned()),
            detail_args: None,
            expires_at: Some(sess.expires_at),
            progress: Some(70),
            image: None,
            poll_after_ms: Some(1200),
            patch: None,
        }),
        QrPollResult::Confirmed => {
            let cookie = exchange_qr_cookie(&sess.app, &sess.uid, cfg)?;
            Ok(ActionState {
                session: None,
                status: "success".to_owned(),
                message: None,
                message_key: Some("auth.success".to_owned()),
                message_args: None,
                detail: None,
                detail_key: Some("auth.success_cookie_detail".to_owned()),
                detail_args: None,
                expires_at: None,
                progress: Some(100),
                image: None,
                poll_after_ms: None,
                patch: Some(json!({ "cookie": cookie })),
            })
        }
        QrPollResult::Expired => Ok(expired_state()),
        QrPollResult::Canceled => Ok(canceled_state()),
    }
}

fn handle_open_qr_start(body: &[u8], cfg: &Drive115Config) -> Result<ActionState, ExtensionError> {
    let input: Value = serde_json::from_slice(body).unwrap_or_else(|_| json!({}));
    let client_id = input
        .get("open_client_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| cfg.open_client_id.trim());
    if client_id.is_empty() {
        return Ok(ActionState {
            session: None,
            status: "error".to_owned(),
            message: None,
            message_key: Some("error.missing_client_id".to_owned()),
            message_args: None,
            detail: None,
            detail_key: None,
            detail_args: None,
            expires_at: None,
            progress: None,
            image: None,
            poll_after_ms: None,
            patch: None,
        });
    }

    let (code_verifier, code_challenge) = generate_pkce_pair(client_id, host::now_ms());
    let form = form_encode(&[
        ("client_id", client_id),
        ("code_challenge", &code_challenge),
        ("code_challenge_method", "sha256"),
    ]);
    let mut headers = default_headers(cfg);
    headers.push(Header {
        name: "content-type".to_owned(),
        value: "application/x-www-form-urlencoded".to_owned(),
    });
    let (val, _) = http_request_json(
        "POST",
        "https://passportapi.115.com/open/authDeviceCode",
        headers,
        Some(form.into_bytes()),
        Some(10_000),
    )?;
    let data = val.get("data").unwrap_or(&val);

    let uid = json_str(data, &["uid"]).ok_or_else(|| {
        cue_extension_sdk::prelude::err_internal(format!("115 Open authDeviceCode missing uid: {val}"))
    })?;
    let time = json_i64(data, &["time"]).unwrap_or_else(|| host::now_ms() / 1000);
    let sign = json_str(data, &["sign"]).ok_or_else(|| {
        cue_extension_sdk::prelude::err_internal(format!("115 Open authDeviceCode missing sign: {val}"))
    })?;
    let qrcode = json_str(data, &["qrcode"]).ok_or_else(|| {
        cue_extension_sdk::prelude::err_internal(format!("115 Open authDeviceCode missing qrcode: {val}"))
    })?;

    let now_sec = host::now_ms() / 1000;
    let expires_at = now_sec + QR_EXPIRES_IN_SEC;
    let session = encode_session(&OpenQrSession {
        client_id: client_id.to_owned(),
        uid,
        time,
        sign,
        code_verifier,
        expires_at,
    })?;

    let mut detail_args = BTreeMap::new();
    detail_args.insert("client_id".to_owned(), client_id.to_owned());

    Ok(ActionState {
        session: Some(session),
        status: "pending".to_owned(),
        message: Some("Scan with the 115 mobile app".to_owned()),
        message_key: Some("auth.scan_prompt".to_owned()),
        message_args: None,
        detail: None,
        detail_key: Some("auth.open_scan_detail".to_owned()),
        detail_args: Some(detail_args),
        expires_at: Some(expires_at),
        progress: Some(15),
        image: Some(ActionImage {
            kind: "qr".to_owned(),
            value: qrcode,
            alt: Some("115 Open OAuth QR".to_owned()),
        }),
        poll_after_ms: Some(2000),
        patch: None,
    })
}

fn handle_open_qr_poll(body: &[u8], cfg: &Drive115Config) -> Result<ActionState, ExtensionError> {
    let input: Value = serde_json::from_slice(body).unwrap_or_else(|_| json!({}));
    let raw_session = input
        .get("session")
        .and_then(Value::as_str)
        .ok_or_else(|| cue_extension_sdk::prelude::err_invalid("missing session"))?;
    let sess: OpenQrSession = decode_session(raw_session)?;

    let now_sec = host::now_ms() / 1000;
    if now_sec >= sess.expires_at {
        return Ok(expired_state());
    }

    match poll_qr_status(&sess.uid, sess.time, &sess.sign, cfg)? {
        QrPollResult::Pending => Ok(ActionState {
            session: Some(raw_session.to_owned()),
            status: "pending".to_owned(),
            message: None,
            message_key: Some("auth.scan_prompt".to_owned()),
            message_args: None,
            detail: None,
            detail_key: None,
            detail_args: None,
            expires_at: Some(sess.expires_at),
            progress: Some(25),
            image: None,
            poll_after_ms: Some(2000),
            patch: None,
        }),
        QrPollResult::Scanned => Ok(ActionState {
            session: Some(raw_session.to_owned()),
            status: "scanned".to_owned(),
            message: None,
            message_key: Some("auth.scanned".to_owned()),
            message_args: None,
            detail: None,
            detail_key: Some("auth.scanned_detail".to_owned()),
            detail_args: None,
            expires_at: Some(sess.expires_at),
            progress: Some(70),
            image: None,
            poll_after_ms: Some(1500),
            patch: None,
        }),
        QrPollResult::Confirmed => {
            let form = form_encode(&[
                ("uid", &sess.uid),
                ("code_verifier", &sess.code_verifier),
            ]);
            let mut headers = default_headers(cfg);
            headers.push(Header {
                name: "content-type".to_owned(),
                value: "application/x-www-form-urlencoded".to_owned(),
            });
            let (val, _) = http_request_json(
                "POST",
                "https://passportapi.115.com/open/deviceCodeToToken",
                headers,
                Some(form.into_bytes()),
                Some(10_000),
            )?;
            let data = val.get("data").unwrap_or(&val);
            let refresh_token = json_str(data, &["refresh_token"]).ok_or_else(|| {
                cue_extension_sdk::prelude::err_internal(format!(
                    "115 Open deviceCodeToToken missing refresh_token: {val}"
                ))
            })?;
            // Persist access token into KV if we already have an instance_id (editing existing instance).
            if let Some(access_token) = json_str(data, &["access_token"]) {
                let expires_in = json_i64(data, &["expires_in"]).unwrap_or(7200);
                crate::api::open::save_token_pair(
                    &refresh_token,
                    &access_token,
                    &refresh_token,
                    expires_in,
                );
            }
            Ok(ActionState {
                session: None,
                status: "success".to_owned(),
                message: None,
                message_key: Some("auth.success".to_owned()),
                message_args: None,
                detail: None,
                detail_key: Some("auth.success_open_detail".to_owned()),
                detail_args: None,
                expires_at: None,
                progress: Some(100),
                image: None,
                poll_after_ms: None,
                patch: Some(json!({
                    "open_client_id": sess.client_id,
                    "open_refresh_token": refresh_token
                })),
            })
        }
        QrPollResult::Expired => Ok(expired_state()),
        QrPollResult::Canceled => Ok(canceled_state()),
    }
}

enum QrPollResult {
    Pending,
    Scanned,
    Confirmed,
    Expired,
    Canceled,
}

fn poll_qr_status(
    uid: &str,
    time: i64,
    sign: &str,
    cfg: &Drive115Config,
) -> Result<QrPollResult, ExtensionError> {
    let url = format!(
        "https://qrcodeapi.115.com/get/status/?uid={}&time={time}&sign={}",
        url_encode(uid),
        url_encode(sign)
    );
    let resp = match host::http_fetch(&HttpRequest {
        method: "GET".to_owned(),
        url,
        headers: default_headers(cfg),
        body: None,
        timeout_ms: Some(QR_POLL_TIMEOUT_MS),
    }) {
        Ok(r) => r,
        // 115's `/get/status/` is a ~30s long-poll endpoint; hitting our 4s client timeout
        // simply means the user hasn't scanned yet.
        Err(e) if e.retryable => return Ok(QrPollResult::Pending),
        Err(e) => return Err(e),
    };

    let val: Value = match serde_json::from_slice(&resp.body) {
        Ok(v) => v,
        Err(_) => return Ok(QrPollResult::Pending),
    };
    let data = val.get("data").unwrap_or(&val);
    let status = json_i64(data, &["status"]).unwrap_or(0);
    Ok(match status {
        0 => QrPollResult::Pending,
        1 => QrPollResult::Scanned,
        2 => QrPollResult::Confirmed,
        -1 => QrPollResult::Expired,
        -2 => QrPollResult::Canceled,
        _ => QrPollResult::Pending,
    })
}

fn exchange_qr_cookie(app: &str, uid: &str, cfg: &Drive115Config) -> Result<String, ExtensionError> {
    let url = format!("https://passportapi.115.com/app/1.0/{app}/1.0/login/qrcode/");
    let form = form_encode(&[("account", uid), ("app", app)]);
    let mut headers = default_headers(cfg);
    headers.push(Header {
        name: "content-type".to_owned(),
        value: "application/x-www-form-urlencoded".to_owned(),
    });
    let (val, _) = http_request_json("POST", &url, headers, Some(form.into_bytes()), Some(10_000))?;
    let cookie_obj = val
        .get("data")
        .and_then(|d| d.get("cookie"))
        .and_then(Value::as_object)
        .ok_or_else(|| {
            cue_extension_sdk::prelude::err_internal(format!(
                "115 QR login response missing data.cookie: {val}"
            ))
        })?;

    let mut pairs = Vec::new();
    for (k, v) in cookie_obj {
        if let Some(s) = v.as_str() {
            pairs.push(format!("{k}={s}"));
        } else if let Some(n) = v.as_i64() {
            pairs.push(format!("{k}={n}"));
        }
    }
    let raw = pairs.join("; ");
    normalize_cookie(&raw).ok_or_else(|| {
        cue_extension_sdk::prelude::err_internal(format!("incomplete cookie from 115 QR login: {raw}"))
    })
}

fn sanitize_qr_app(raw: &str) -> &'static str {
    let lower = raw.trim().to_ascii_lowercase();
    for &app in VALID_QR_APPS {
        if app == lower {
            return app;
        }
    }
    "alipaymini"
}

fn default_headers(cfg: &Drive115Config) -> Vec<Header> {
    let ua = cfg.effective_user_agent();
    vec![Header {
        name: "user-agent".to_owned(),
        value: if ua.is_empty() {
            DEFAULT_USER_AGENT.to_owned()
        } else {
            ua.to_owned()
        },
    }]
}

fn expired_state() -> ActionState {
    ActionState {
        session: None,
        status: "expired".to_owned(),
        message: None,
        message_key: Some("auth.expired".to_owned()),
        message_args: None,
        detail: None,
        detail_key: Some("auth.expired_detail".to_owned()),
        detail_args: None,
        expires_at: None,
        progress: None,
        image: None,
        poll_after_ms: None,
        patch: None,
    }
}

fn canceled_state() -> ActionState {
    ActionState {
        session: None,
        status: "canceled".to_owned(),
        message: None,
        message_key: Some("auth.canceled".to_owned()),
        message_args: None,
        detail: None,
        detail_key: Some("auth.canceled_detail".to_owned()),
        detail_args: None,
        expires_at: None,
        progress: None,
        image: None,
        poll_after_ms: None,
        patch: None,
    }
}

/// Generates a 64-byte URL-safe PKCE `code_verifier` and its Base64url SHA-256 `code_challenge`.
pub fn generate_pkce_pair(client_id: &str, now_ms: i64) -> (String, String) {
    let mut h1 = Sha256::new();
    h1.update(b"cue-ext-115-pkce-v1:");
    h1.update(client_id.as_bytes());
    h1.update(now_ms.to_be_bytes());
    let d1 = h1.finalize();

    let mut h2 = Sha256::new();
    h2.update(d1);
    h2.update((now_ms.wrapping_mul(6364136223846793005)).to_be_bytes());
    let d2 = h2.finalize();

    let mut raw = [0u8; 48];
    raw[..32].copy_from_slice(&d1);
    raw[32..].copy_from_slice(&d2[..16]);
    let verifier = URL_SAFE_NO_PAD.encode(raw);

    let challenge_digest = Sha256::digest(verifier.as_bytes());
    let challenge = URL_SAFE_NO_PAD.encode(challenge_digest);
    (verifier, challenge)
}

fn encode_session<T: Serialize>(sess: &T) -> Result<String, ExtensionError> {
    let bytes = serde_json::to_vec(sess)
        .map_err(|e| cue_extension_sdk::prelude::err_internal(e.to_string()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn decode_session<T: for<'de> Deserialize<'de>>(token: &str) -> Result<T, ExtensionError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(token.trim())
        .map_err(|_| cue_extension_sdk::prelude::err_invalid("invalid session encoding"))?;
    serde_json::from_slice(&bytes)
        .map_err(|_| cue_extension_sdk::prelude::err_invalid("invalid session payload"))
}

fn json_response<T: Serialize>(status: u16, body: &T) -> RouteResponse {
    RouteResponse {
        status,
        headers: vec![
            Header {
                name: "content-type".to_owned(),
                value: "application/json; charset=utf-8".to_owned(),
            },
            Header {
                name: "cache-control".to_owned(),
                value: "no-store".to_owned(),
            },
        ],
        body: serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_pair_is_valid_base64url_and_s256() {
        let (verifier, challenge) = generate_pkce_pair("100190001", 1_710_000_000_123);
        assert!(verifier.len() >= 43 && verifier.len() <= 128);
        assert!(!verifier.contains('='));
        assert!(!challenge.contains('='));
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        assert_eq!(challenge, expected);
    }

    #[test]
    fn cookie_session_roundtrips_cleanly() {
        let orig = CookieQrSession {
            app: "alipaymini".to_owned(),
            uid: "abc-uid".to_owned(),
            time: 1_700_000_000,
            sign: "sig123".to_owned(),
            expires_at: 1_700_000_180,
        };
        let tok = encode_session(&orig).expect("encode");
        let back: CookieQrSession = decode_session(&tok).expect("decode");
        assert_eq!(back.uid, orig.uid);
        assert_eq!(back.sign, orig.sign);
        assert_eq!(back.app, orig.app);
    }
}
