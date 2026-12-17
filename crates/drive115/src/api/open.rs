//! 115 Official Open Platform OAuth API client (`proapi.115.com/open/*`).
//!
//! Handles single-use `refresh_token` rotation safely by immediately persisting the rotated
//! token pair into Cue's `ext_kv` store keyed by a fingerprint of the configured seed token.

use cue_extension_sdk::prelude::{
    ErrorCode, ExtensionError, Header, err, err_internal, err_not_found, host, kv_get_json,
    kv_set_json, t,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    api::{
        check_115_response_at, cookie::parse_paths_ancestors, form_encode,
        http_request_json_grouped, url_encode,
    },
    config::Drive115Config,
    model::{
        CachedDownUrl, CachedEntryMeta, UserSpaceInfo, json_i64, json_str, json_u64,
        parse_115_list_item,
    },
};

const KV_OPEN_TOKEN_KEY: &str = "open.oauth.token.v1";
const PAGE_LIMIT: usize = 1150;
const DOWNURL_CACHE_TTL_MS: i64 = 25 * 60 * 1000;
const TOKEN_REFRESH_MARGIN_MS: i64 = 5 * 60 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredOpenToken {
    /// Fingerprint of `config.open_refresh_token` when this token chain was initialized.
    /// If the user re-authorizes with a fresh refresh token in config, the stale KV entry is replaced.
    seed_hash: String,
    access_token: String,
    refresh_token: String,
    expires_at_ms: i64,
}

fn hash_seed(seed_refresh_token: &str) -> String {
    let digest = Sha256::digest(seed_refresh_token.as_bytes());
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Persists a freshly obtained Open Platform token pair in `ext_kv` (best-effort if pre-instance).
pub fn save_token_pair(
    seed_refresh_token: &str,
    access_token: &str,
    current_refresh_token: &str,
    expires_in_sec: i64,
) {
    let now_ms = host::now_ms();
    let rec = StoredOpenToken {
        seed_hash: hash_seed(seed_refresh_token),
        access_token: access_token.to_owned(),
        refresh_token: current_refresh_token.to_owned(),
        expires_at_ms: now_ms + expires_in_sec.max(60) * 1000,
    };
    let _ = kv_set_json(KV_OPEN_TOKEN_KEY, &rec);
}

fn ensure_access_token(cfg: &Drive115Config) -> Result<String, ExtensionError> {
    let seed_refresh = cfg.validated_open_refresh_token()?;
    let seed_hash = hash_seed(&seed_refresh);
    let now_ms = host::now_ms();

    let mut active_refresh = seed_refresh.clone();
    if let Some(stored) = kv_get_json::<StoredOpenToken>(KV_OPEN_TOKEN_KEY)
        && stored.seed_hash == seed_hash
    {
        if !stored.access_token.is_empty()
            && stored.expires_at_ms > now_ms + TOKEN_REFRESH_MARGIN_MS
        {
            return Ok(stored.access_token);
        }
        if !stored.refresh_token.is_empty() {
            active_refresh = stored.refresh_token;
        }
    }

    // Refresh via `passportapi.115.com/open/refreshToken`.
    // 115 Open refresh tokens are single-use: persist the rotated token immediately!
    let form = form_encode(&[("refresh_token", &active_refresh)]);
    let headers = vec![
        Header {
            name: "user-agent".to_owned(),
            value: cfg.effective_user_agent().to_owned(),
        },
        Header {
            name: "content-type".to_owned(),
            value: "application/x-www-form-urlencoded".to_owned(),
        },
    ];
    let url = "https://passportapi.115.com/open/refreshToken";
    let (val, _) = http_request_json_grouped(
        "POST",
        url,
        headers,
        Some(form.into_bytes()),
        Some(12_000),
        None,
    )?;
    check_115_response_at(url, &val)?;

    let data = val.get("data").unwrap_or(&val);
    let access_token = json_str(data, &["access_token"])
        .ok_or_else(|| err(ErrorCode::AuthRequired, t!("error.auth_expired")))?;
    let next_refresh = json_str(data, &["refresh_token"]).unwrap_or(active_refresh);
    let expires_in = json_i64(data, &["expires_in"]).unwrap_or(7200);

    save_token_pair(&seed_refresh, &access_token, &next_refresh, expires_in);
    Ok(access_token)
}

fn bearer_headers(access_token: &str, ua: &str) -> Vec<Header> {
    vec![
        Header {
            name: "authorization".to_owned(),
            value: format!("Bearer {access_token}"),
        },
        Header {
            name: "user-agent".to_owned(),
            value: ua.to_owned(),
        },
    ]
}

fn bearer_form_headers(access_token: &str, ua: &str) -> Vec<Header> {
    let mut headers = bearer_headers(access_token, ua);
    headers.push(Header {
        name: "content-type".to_owned(),
        value: "application/x-www-form-urlencoded".to_owned(),
    });
    headers
}

pub fn user_space_info(cfg: &Drive115Config) -> Result<UserSpaceInfo, ExtensionError> {
    let token = ensure_access_token(cfg)?;
    let url = "https://proapi.115.com/open/user/info";
    let (val, _) = http_request_json_grouped(
        "GET",
        url,
        bearer_headers(&token, cfg.effective_user_agent()),
        None,
        Some(12_000),
        None,
    )?;
    check_115_response_at(url, &val)?;

    let data = val.get("data").unwrap_or(&val);
    let user_label = json_str(data, &["user_name", "user_id"]).unwrap_or_else(|| "115".to_owned());
    let space = data.get("rt_space_info").unwrap_or(data);
    let total_bytes = space
        .get("all_total")
        .and_then(|v| json_u64(v, &["size"]))
        .or_else(|| json_u64(space, &["all_total"]));
    let used_bytes = space
        .get("all_use")
        .and_then(|v| json_u64(v, &["size"]))
        .or_else(|| json_u64(space, &["all_use"]));

    Ok(UserSpaceInfo {
        user_label,
        used_bytes,
        total_bytes,
    })
}

pub fn list_dir_page(
    cfg: &Drive115Config,
    cid: &str,
    offset: usize,
) -> Result<(Vec<CachedEntryMeta>, Option<usize>), ExtensionError> {
    let token = ensure_access_token(cfg)?;
    let url = format!(
        "https://proapi.115.com/open/ufile/files?cid={}&limit={PAGE_LIMIT}&offset={offset}&cur=1&show_dir=1",
        url_encode(cid)
    );
    let (val, _) = http_request_json_grouped(
        "GET",
        &url,
        bearer_headers(&token, cfg.effective_user_agent()),
        None,
        Some(15_000),
        Some("list"),
    )?;
    check_115_response_at(&url, &val)?;

    let raw_items = val
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let count = json_u64(&val, &["count"]).unwrap_or(0) as usize;
    let items: Vec<CachedEntryMeta> = raw_items
        .iter()
        .filter_map(|item| parse_115_list_item(item, cid))
        .collect();

    let next_offset = offset.saturating_add(raw_items.len());
    let has_more = !raw_items.is_empty() && (next_offset < count || raw_items.len() >= PAGE_LIMIT);
    Ok((items, has_more.then_some(next_offset)))
}

/// Preloads one page of immediate subdirectories under `cid` using `nf=1` (folders-only hint).
pub fn list_immediate_dirs_page(
    cfg: &Drive115Config,
    cid: &str,
    offset: usize,
) -> Result<(Vec<CachedEntryMeta>, Option<usize>), ExtensionError> {
    let token = ensure_access_token(cfg)?;
    let url = format!(
        "https://proapi.115.com/open/ufile/files?cid={}&limit={PAGE_LIMIT}&offset={offset}&cur=1&show_dir=1&nf=1",
        url_encode(cid)
    );
    let (val, _) = http_request_json_grouped(
        "GET",
        &url,
        bearer_headers(&token, cfg.effective_user_agent()),
        None,
        Some(15_000),
        Some("list"),
    )?;
    check_115_response_at(&url, &val)?;

    let raw_items = val
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let count = json_u64(&val, &["count"]).unwrap_or(0) as usize;
    let dirs: Vec<CachedEntryMeta> = raw_items
        .iter()
        .filter_map(|item| parse_115_list_item(item, cid))
        .filter(|m| m.is_dir)
        .collect();

    let next_offset = offset.saturating_add(raw_items.len());
    let has_more = !raw_items.is_empty() && (next_offset < count || raw_items.len() >= PAGE_LIMIT);
    Ok((dirs, has_more.then_some(next_offset)))
}

/// Lists one flat recursive page of descendant files under `root_cid` via OpenAPI (`cur=0&show_dir=0&asc=1`).
pub fn list_subtree_flat_page(
    cfg: &Drive115Config,
    root_cid: &str,
    offset: usize,
    prev_count: Option<usize>,
) -> Result<crate::api::cookie::FlatFilesPage, ExtensionError> {
    let token = ensure_access_token(cfg)?;

    let fetch_page = |req_offset: usize| -> Result<(Vec<CachedEntryMeta>, usize, usize), ExtensionError> {
        let url = format!(
            "https://proapi.115.com/open/ufile/files?cid={}&limit={PAGE_LIMIT}&offset={req_offset}&cur=0&show_dir=0&o=user_ptime&asc=1",
            url_encode(root_cid)
        );
        let (val, _) = http_request_json_grouped(
            "GET",
            &url,
            bearer_headers(&token, cfg.effective_user_agent()),
            None,
            Some(15_000),
            Some("list"),
        )?;
        check_115_response_at(&url, &val)?;

        let raw_items = val
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let count = json_u64(&val, &["count"]).unwrap_or(0) as usize;
        let raw_len = raw_items.len();
        let items: Vec<CachedEntryMeta> = raw_items
            .iter()
            .filter_map(|item| parse_115_list_item(item, root_cid))
            .filter(|m| !m.is_dir)
            .collect();
        Ok((items, raw_len, count))
    };

    let (mut items, raw_len, count) = fetch_page(offset)?;

    if let Some(pc) = prev_count
        && count < pc
        && offset > 0
    {
        let back_offset = offset.saturating_sub(PAGE_LIMIT);
        if let Ok((overlap_items, _, _)) = fetch_page(back_offset) {
            let mut seen: std::collections::HashSet<String> =
                items.iter().map(|m| m.id.clone()).collect();
            let mut merged = Vec::with_capacity(overlap_items.len() + items.len());
            for item in overlap_items {
                if seen.insert(item.id.clone()) {
                    merged.push(item);
                }
            }
            merged.append(&mut items);
            items = merged;
        }
    }

    let next_offset = offset.saturating_add(raw_len);
    let has_more = raw_len > 0 && (next_offset < count || raw_len >= PAGE_LIMIT);
    Ok((items, has_more.then_some((next_offset, count))))
}

/// Resolves the ancestor folder chain for `folder_id` in a single lightweight
/// `open/ufile/files?cid=...&limit=1&cur=1` call (reading the `path` array).
/// Falls back to `open/folder/get_info` only if `path` is absent.
pub fn resolve_ancestors(
    cfg: &Drive115Config,
    folder_id: &str,
) -> Result<Vec<CachedEntryMeta>, ExtensionError> {
    if folder_id == "0" || folder_id.trim().is_empty() {
        return Ok(Vec::new());
    }
    let token = ensure_access_token(cfg)?;

    let fast_url = format!(
        "https://proapi.115.com/open/ufile/files?cid={}&limit=1&cur=1&show_dir=1",
        url_encode(folder_id)
    );
    let (fast_val, _) = http_request_json_grouped(
        "GET",
        &fast_url,
        bearer_headers(&token, cfg.effective_user_agent()),
        None,
        Some(10_000),
        Some("list"),
    )?;
    match check_115_response_at(&fast_url, &fast_val) {
        Ok(()) => {
            let path_arr = fast_val
                .get("path")
                .and_then(Value::as_array)
                .or_else(|| fast_val.get("data").and_then(|d| d.get("path")).and_then(Value::as_array));
            if let Some(paths) = path_arr {
                let chain = parse_paths_ancestors(paths, folder_id, None, None, None);
                if chain.last().map(|e| e.id.as_str()) == Some(folder_id) {
                    return Ok(chain);
                }
                return Ok(Vec::new());
            }
        }
        Err(e) if e.code == ErrorCode::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    }

    let url = format!(
        "https://proapi.115.com/open/folder/get_info?file_id={}",
        url_encode(folder_id)
    );
    let (val, _) = http_request_json_grouped(
        "GET",
        &url,
        bearer_headers(&token, cfg.effective_user_agent()),
        None,
        Some(10_000),
        Some("list"),
    )?;
    match check_115_response_at(&url, &val) {
        Ok(()) => {}
        Err(e) if e.code == ErrorCode::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    }

    let data = val.get("data").unwrap_or(&val);
    let paths = data
        .get("paths")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let self_name = json_str(data, &["file_name", "fn"]);
    let self_mtime = json_i64(data, &["utime", "ptime"]);
    let self_pc = json_str(data, &["pick_code"]);
    Ok(parse_paths_ancestors(
        paths,
        folder_id,
        self_name.as_deref(),
        self_mtime,
        self_pc.as_deref(),
    ))
}

pub fn stat_entry(
    cfg: &Drive115Config,
    entry_id: &str,
) -> Result<Option<CachedEntryMeta>, ExtensionError> {
    let token = ensure_access_token(cfg)?;
    let url = format!(
        "https://proapi.115.com/open/folder/get_info?file_id={}",
        url_encode(entry_id)
    );
    let (val, _) = http_request_json_grouped(
        "GET",
        &url,
        bearer_headers(&token, cfg.effective_user_agent()),
        None,
        Some(10_000),
        None,
    )?;
    match check_115_response_at(&url, &val) {
        Ok(()) => {}
        Err(e) if e.code == ErrorCode::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }

    let data = val.get("data").unwrap_or(&val);
    let Some(name) = json_str(data, &["file_name", "fn"]) else {
        return Ok(None);
    };
    let is_dir = json_str(data, &["file_category"])
        .map(|c| c == "0")
        .unwrap_or(true);
    let parent_id = data
        .get("paths")
        .and_then(Value::as_array)
        .and_then(|paths| {
            if paths.len() >= 2 {
                let last_id = json_str(&paths[paths.len() - 1], &["file_id"]);
                if last_id.as_deref() == Some(entry_id) {
                    json_str(&paths[paths.len() - 2], &["file_id"])
                } else {
                    last_id
                }
            } else {
                Some("0".to_owned())
            }
        });
    Ok(Some(CachedEntryMeta {
        id: json_str(data, &["file_id"]).unwrap_or_else(|| entry_id.to_owned()),
        parent_id,
        name,
        is_dir,
        size: if is_dir {
            0
        } else {
            json_u64(data, &["size_byte", "size", "file_size"]).unwrap_or(0)
        },
        modified_at: json_i64(data, &["utime", "ptime"]),
        pickcode: json_str(data, &["pick_code"]),
        sha1: json_str(data, &["sha1"]),
    }))
}

pub fn mkdir(
    cfg: &Drive115Config,
    parent_id: &str,
    name: &str,
) -> Result<CachedEntryMeta, ExtensionError> {
    let token = ensure_access_token(cfg)?;
    let form = form_encode(&[("pid", parent_id), ("file_name", name)]);
    let url = "https://proapi.115.com/open/folder/add";
    let (val, _) = http_request_json_grouped(
        "POST",
        url,
        bearer_form_headers(&token, cfg.effective_user_agent()),
        Some(form.into_bytes()),
        Some(12_000),
        Some("write"),
    )?;
    check_115_response_at(url, &val)?;

    let data = val.get("data").unwrap_or(&val);
    let id = json_str(data, &["file_id", "cid"])
        .ok_or_else(|| err_internal(format!("115 open/folder/add missing file_id: {val}")))?;
    Ok(CachedEntryMeta {
        id,
        parent_id: Some(parent_id.to_owned()),
        name: name.to_owned(),
        is_dir: true,
        size: 0,
        modified_at: Some(host::now_ms() / 1000),
        pickcode: None,
        sha1: None,
    })
}

pub fn move_only(
    cfg: &Drive115Config,
    entry_id: &str,
    dest_parent_id: &str,
) -> Result<(), ExtensionError> {
    let token = ensure_access_token(cfg)?;
    let form = form_encode(&[("file_ids", entry_id), ("to_cid", dest_parent_id)]);
    let url = "https://proapi.115.com/open/ufile/move";
    let (val, _) = http_request_json_grouped(
        "POST",
        url,
        bearer_form_headers(&token, cfg.effective_user_agent()),
        Some(form.into_bytes()),
        Some(12_000),
        Some("write"),
    )?;
    check_115_response_at(url, &val)
}

pub fn batch_move(
    cfg: &Drive115Config,
    entry_ids: &[String],
    dest_parent_id: &str,
) -> Result<(), ExtensionError> {
    if entry_ids.is_empty() {
        return Ok(());
    }
    let token = ensure_access_token(cfg)?;
    let joined = entry_ids.join(",");
    let form = form_encode(&[("file_ids", joined.as_str()), ("to_cid", dest_parent_id)]);
    let url = "https://proapi.115.com/open/ufile/move";
    let (val, _) = http_request_json_grouped(
        "POST",
        url,
        bearer_form_headers(&token, cfg.effective_user_agent()),
        Some(form.into_bytes()),
        Some(60_000),
        Some("write"),
    )?;
    check_115_response_at(url, &val)
}

pub fn rename_only(
    cfg: &Drive115Config,
    entry_id: &str,
    new_name: &str,
) -> Result<(), ExtensionError> {
    let token = ensure_access_token(cfg)?;
    let form = form_encode(&[("file_id", entry_id), ("file_name", new_name)]);
    let url = "https://proapi.115.com/open/ufile/update";
    let (val, _) = http_request_json_grouped(
        "POST",
        url,
        bearer_form_headers(&token, cfg.effective_user_agent()),
        Some(form.into_bytes()),
        Some(12_000),
        Some("write"),
    )?;
    check_115_response_at(url, &val)
}

pub fn remove_entry(cfg: &Drive115Config, entry_id: &str) -> Result<(), ExtensionError> {
    let token = ensure_access_token(cfg)?;
    let form = form_encode(&[("file_ids", entry_id)]);
    let url = "https://proapi.115.com/open/ufile/delete";
    let (val, _) = http_request_json_grouped(
        "POST",
        url,
        bearer_form_headers(&token, cfg.effective_user_agent()),
        Some(form.into_bytes()),
        Some(12_000),
        Some("write"),
    )?;
    match check_115_response_at(url, &val) {
        Ok(()) => Ok(()),
        Err(e) if e.code == ErrorCode::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub fn fetch_download_url(
    cfg: &Drive115Config,
    pickcode: &str,
    user_agent_override: Option<&str>,
) -> Result<CachedDownUrl, ExtensionError> {
    let token = ensure_access_token(cfg)?;
    let ua = user_agent_override
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| cfg.effective_user_agent());
    let form = form_encode(&[("pick_code", pickcode)]);
    let url = "https://proapi.115.com/open/ufile/downurl";
    let (val, _) = http_request_json_grouped(
        "POST",
        url,
        bearer_form_headers(&token, ua),
        Some(form.into_bytes()),
        Some(12_000),
        Some("playback"),
    )?;
    check_115_response_at(url, &val)?;

    let data = val.get("data").unwrap_or(&val);
    let download_url = crate::api::cookie::extract_downurl_from_decoded(data)
        .or_else(|| json_str(data, &["url"]))
        .ok_or_else(|| err_not_found(t!("error.not_found", target = pickcode)))?;

    Ok(CachedDownUrl {
        url: download_url,
        cookie_header: None,
        user_agent: ua.to_owned(),
        expires_at_ms: host::now_ms() + DOWNURL_CACHE_TTL_MS,
    })
}
