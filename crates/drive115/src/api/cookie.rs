//! 115 Cookie-authenticated Web / Pro / Life API client.

use cue_extension_sdk::prelude::{
    ErrorCode, ExtensionError, Header, err_internal, err_not_found, host, t,
};
use serde_json::{Value, json};

use crate::{
    api::{
        apply_persisted_waf_cookies, check_115_response_at, form_encode, http_request_json_grouped,
        merge_set_cookies, url_encode,
    },
    cipher::{derive_rand_key, m115_decode, m115_encode},
    config::{Drive115Config, extract_uid_from_cookie},
    model::{
        CachedDownUrl, CachedEntryMeta, UserSpaceInfo, json_i64, json_str, json_u64,
        parse_115_list_item,
    },
};

pub const PAGE_LIMIT: usize = 1150;
const DOWNFOLDERS_PAGE_LIMIT: usize = 5000;
const LIFE_PAGE_LIMIT: usize = 100;
/// Download links from 115 CDN are valid for roughly 1-2 hours; cache for 25 minutes safely.
const DOWNURL_CACHE_TTL_MS: i64 = 25 * 60 * 1000;

fn cookie_headers(cookie: &str, ua: &str) -> Vec<Header> {
    vec![
        Header {
            name: "cookie".to_owned(),
            value: apply_persisted_waf_cookies(cookie),
        },
        Header {
            name: "user-agent".to_owned(),
            value: ua.to_owned(),
        },
        Header {
            name: "referer".to_owned(),
            value: "https://115.com/".to_owned(),
        },
    ]
}

fn cookie_form_headers(cookie: &str, ua: &str) -> Vec<Header> {
    let mut headers = cookie_headers(cookie, ua);
    headers.push(Header {
        name: "content-type".to_owned(),
        value: "application/x-www-form-urlencoded".to_owned(),
    });
    headers
}

/// Verifies the Cookie session and fetches account UID & storage quota.
pub fn user_space_info(cfg: &Drive115Config) -> Result<UserSpaceInfo, ExtensionError> {
    let cookie = cfg.validated_cookie()?;
    let ua = cfg.effective_user_agent();
    let uid_hint = extract_uid_from_cookie(&cookie).unwrap_or_else(|| "unknown".to_owned());

    let url = "https://webapi.115.com/files/index_info";
    let (val, _) = http_request_json_grouped(
        "GET",
        url,
        cookie_headers(&cookie, ua),
        None,
        Some(12_000),
        None,
    )?;
    check_115_response_at(url, &val)?;

    let data = val.get("data").unwrap_or(&val);
    let space = data.get("space_info").unwrap_or(data);
    let total_bytes = space
        .get("all_total")
        .and_then(|v| json_u64(v, &["size"]))
        .or_else(|| json_u64(space, &["all_total"]));
    let used_bytes = space
        .get("all_use")
        .and_then(|v| json_u64(v, &["size"]))
        .or_else(|| json_u64(space, &["all_use"]));

    Ok(UserSpaceInfo {
        user_label: uid_hint,
        used_bytes,
        total_bytes,
    })
}

/// Lists one page of immediate children under `cid` using `webapi.115.com/files`.
pub fn list_dir_page(
    cfg: &Drive115Config,
    cid: &str,
    offset: usize,
) -> Result<(Vec<CachedEntryMeta>, Option<usize>), ExtensionError> {
    let cookie = cfg.validated_cookie()?;
    let ua = cfg.effective_user_agent();

    let url = format!(
        "https://webapi.115.com/files?aid=1&cid={}&o=user_ptime&asc=0&offset={offset}&show_dir=1&cur=1&limit={PAGE_LIMIT}&snap=0&record_open_time=0&fc_mix=0&natsort=1&format=json",
        url_encode(cid)
    );
    let (val, _) = http_request_json_grouped(
        "GET",
        &url,
        cookie_headers(&cookie, ua),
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

/// Bulk-fetches up to 5,000 recursive descendant directories under `dir_pickcode` in a single
/// request via `webapi.115.com/files/downfolders`.
pub fn list_subtree_dirs_page(
    cfg: &Drive115Config,
    dir_pickcode: &str,
    page: usize,
) -> Result<(Vec<CachedEntryMeta>, Option<usize>), ExtensionError> {
    let cookie = cfg.validated_cookie()?;
    let ua = cfg.effective_user_agent();
    let req_page = page.max(1);
    let url = format!(
        "https://webapi.115.com/files/downfolders?pickcode={}&page={req_page}&per_page={DOWNFOLDERS_PAGE_LIMIT}",
        url_encode(dir_pickcode)
    );
    let (val, _) = http_request_json_grouped(
        "GET",
        &url,
        cookie_headers(&cookie, ua),
        None,
        Some(15_000),
        Some("list"),
    )?;
    check_115_response_at(&url, &val)?;
    let (items, has_next) = parse_downfolders_response(&val);
    let next_page = (has_next && !items.is_empty()).then_some(req_page + 1);
    Ok((items, next_page))
}

/// Parses `webapi.115.com/files/downfolders` JSON payload into `(dirs, has_next_page)`.
pub fn parse_downfolders_response(val: &Value) -> (Vec<CachedEntryMeta>, bool) {
    let Some(data) = val.get("data") else {
        return (Vec::new(), false);
    };
    let raw_list = data
        .get("list")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut dirs = Vec::with_capacity(raw_list.len());
    for item in raw_list {
        let Some(id) = json_str(item, &["fid", "cid"]) else {
            continue;
        };
        let Some(name) = json_str(item, &["fn", "n", "file_name"]) else {
            continue;
        };
        let parent_id = json_str(item, &["pid", "parent_id"]);
        dirs.push(CachedEntryMeta {
            id,
            parent_id,
            name,
            is_dir: true,
            size: 0,
            modified_at: None,
            pickcode: json_str(item, &["pc", "pick_code"]),
            sha1: None,
        });
    }
    let has_next = match data.get("has_next_page") {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0) != 0,
        Some(Value::String(s)) => matches!(s.trim(), "1" | "true" | "True"),
        _ => raw_list.len() >= DOWNFOLDERS_PAGE_LIMIT,
    };
    (dirs, has_next)
}

/// Lists one flat recursive page of descendant files under `root_cid` (`show_dir=0`, `cur=0`, `asc=1`).
///
/// Uses ascending creation/modify order (`asc=1`) so newly uploaded files append at the tail.
/// If `prev_count` indicates deletions occurred while paused (`count < prev_count`), performs
/// a 1-page overlap back-step so shifted items at the page boundary are never skipped.
pub type FlatFilesPage = (Vec<CachedEntryMeta>, Option<(usize, usize)>);

pub fn list_subtree_flat_page(
    cfg: &Drive115Config,
    root_cid: &str,
    offset: usize,
    prev_count: Option<usize>,
) -> Result<FlatFilesPage, ExtensionError> {
    let cookie = cfg.validated_cookie()?;
    let ua = cfg.effective_user_agent();

    let fetch_page = |req_offset: usize| -> Result<(Vec<CachedEntryMeta>, usize, usize), ExtensionError> {
        let url = format!(
            "https://webapi.115.com/files?aid=1&cid={}&o=user_ptime&asc=1&offset={req_offset}&show_dir=0&cur=0&limit={PAGE_LIMIT}&snap=0&record_open_time=0&fc_mix=0&natsort=0&format=json",
            url_encode(root_cid)
        );
        let (val, _) = http_request_json_grouped(
            "GET",
            &url,
            cookie_headers(&cookie, ua),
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

    // Drift protection: if files were removed from this partition while paused, back up 1 page
    // to re-cover any entries that shifted left across the offset boundary.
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

/// Resolves the full ancestor directory chain for `folder_id` in a single lightweight
/// `files?cid=...&limit=1&cur=1` call (reading the `path` array without computing folder stats).
/// Falls back to `category/get` only if `path` is absent.
pub fn resolve_ancestors(
    cfg: &Drive115Config,
    folder_id: &str,
) -> Result<Vec<CachedEntryMeta>, ExtensionError> {
    if folder_id == "0" || folder_id.trim().is_empty() {
        return Ok(Vec::new());
    }
    let cookie = cfg.validated_cookie()?;
    let ua = cfg.effective_user_agent();

    let fast_url = format!(
        "https://webapi.115.com/files?aid=1&cid={}&limit=1&cur=1&show_dir=1&format=json",
        url_encode(folder_id)
    );
    let (val, _) = http_request_json_grouped(
        "GET",
        &fast_url,
        cookie_headers(&cookie, ua),
        None,
        Some(10_000),
        Some("list"),
    )?;
    match check_115_response_at(&fast_url, &val) {
        Ok(()) => {
            if let Some(paths) = val.get("path").and_then(Value::as_array) {
                let chain = parse_paths_ancestors(paths, folder_id, None, None, None);
                // 115 silently falls back to root ("0") when a queried `cid` was deleted.
                if chain.last().map(|e| e.id.as_str()) == Some(folder_id) {
                    return Ok(chain);
                }
                return Ok(Vec::new());
            }
        }
        Err(e) if e.code == ErrorCode::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    }

    // Fallback: `category/get` (only if `files` unexpectedly omitted `path`).
    let cat_url = format!(
        "https://webapi.115.com/category/get?aid=1&cid={}",
        url_encode(folder_id)
    );
    let (cat_val, _) = http_request_json_grouped(
        "GET",
        &cat_url,
        cookie_headers(&cookie, ua),
        None,
        Some(10_000),
        Some("list"),
    )?;
    if let Err(e) = check_115_response_at(&cat_url, &cat_val) {
        if e.code == ErrorCode::NotFound {
            return Ok(Vec::new());
        }
        return Err(e);
    }

    let paths = cat_val
        .get("paths")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let self_name = json_str(&cat_val, &["file_name"]);
    let self_mtime = json_i64(&cat_val, &["utime", "ptime"]);
    let self_pc = json_str(&cat_val, &["pick_code"]);
    Ok(parse_paths_ancestors(
        paths,
        folder_id,
        self_name.as_deref(),
        self_mtime,
        self_pc.as_deref(),
    ))
}

/// Parses 115's `path` / `paths` array (shared by `files`, `category/get`, and `open/folder/get_info`)
/// into an ordered ancestor list excluding root `"0"`, ensuring `target_id` is included at the tail.
pub fn parse_paths_ancestors(
    paths: &[Value],
    target_id: &str,
    target_name: Option<&str>,
    target_mtime: Option<i64>,
    target_pickcode: Option<&str>,
) -> Vec<CachedEntryMeta> {
    let mut out: Vec<CachedEntryMeta> = Vec::with_capacity(paths.len() + 1);
    let mut prev_id = "0".to_owned();
    for seg in paths {
        let Some(fid) = json_str(seg, &["file_id", "cid"]) else {
            continue;
        };
        if fid == "0" {
            prev_id = "0".to_owned();
            continue;
        }
        let Some(fname) = json_str(seg, &["file_name", "name", "n"]) else {
            continue;
        };
        let is_target = fid == target_id;
        out.push(CachedEntryMeta {
            id: fid.clone(),
            parent_id: Some(prev_id.clone()),
            name: fname,
            is_dir: true,
            size: 0,
            modified_at: if is_target { target_mtime } else { None },
            pickcode: if is_target {
                target_pickcode.map(str::to_owned)
            } else {
                None
            },
            sha1: None,
        });
        prev_id = fid;
    }

    if target_id != "0"
        && out.last().map(|e| e.id.as_str()) != Some(target_id)
        && let Some(name) = target_name.filter(|s| !s.trim().is_empty())
    {
        out.push(CachedEntryMeta {
            id: target_id.to_owned(),
            parent_id: Some(prev_id),
            name: name.to_owned(),
            is_dir: true,
            size: 0,
            modified_at: target_mtime,
            pickcode: target_pickcode.map(str::to_owned),
            sha1: None,
        });
    }

    out
}

/// Resolves an absolute path like `/Movies/Action` to a folder ID via `webapi.115.com/files/getid`.
pub fn resolve_dir_id_by_path(
    cfg: &Drive115Config,
    path: &str,
) -> Result<Option<String>, ExtensionError> {
    let cookie = cfg.validated_cookie()?;
    let ua = cfg.effective_user_agent();
    let url = format!(
        "https://webapi.115.com/files/getid?path={}",
        url_encode(path)
    );
    let (val, _) = http_request_json_grouped(
        "GET",
        &url,
        cookie_headers(&cookie, ua),
        None,
        Some(10_000),
        None,
    )?;
    match check_115_response_at(&url, &val) {
        Ok(()) => {}
        Err(e) if e.code == ErrorCode::AuthRequired || e.code == ErrorCode::RateLimited => {
            return Err(e);
        }
        Err(_) => return Ok(None),
    }
    let id = json_str(&val, &["id"]).filter(|s| s != "0");
    Ok(id)
}

/// Queries metadata for a single file or directory ID via `webapi.115.com/files/get_info`.
pub fn stat_entry(
    cfg: &Drive115Config,
    entry_id: &str,
) -> Result<Option<CachedEntryMeta>, ExtensionError> {
    let cookie = cfg.validated_cookie()?;
    let ua = cfg.effective_user_agent();

    let url = format!(
        "https://webapi.115.com/files/get_info?file_id={}",
        url_encode(entry_id)
    );
    let (val, _) = http_request_json_grouped(
        "GET",
        &url,
        cookie_headers(&cookie, ua),
        None,
        Some(10_000),
        None,
    )?;
    match check_115_response_at(&url, &val) {
        Ok(()) => {
            if let Some(arr) = val.get("data").and_then(Value::as_array)
                && let Some(first) = arr.first()
                && let Some(meta) = parse_get_info_item(first, entry_id)
            {
                return Ok(Some(meta));
            }
            if let Some(obj) = val.get("data").and_then(Value::as_object)
                && let Some(meta) = parse_get_info_item(&Value::Object(obj.clone()), entry_id)
            {
                return Ok(Some(meta));
            }
        }
        Err(e) if e.code == ErrorCode::NotFound => return Ok(None),
        Err(e) if e.code == ErrorCode::AuthRequired || e.code == ErrorCode::RateLimited => {
            return Err(e);
        }
        Err(_) => {}
    }

    // Fallback for folder IDs via `category/get`.
    let cat_url = format!(
        "https://webapi.115.com/category/get?aid=1&cid={}",
        url_encode(entry_id)
    );
    let (cat_val, _) = http_request_json_grouped(
        "GET",
        &cat_url,
        cookie_headers(&cookie, ua),
        None,
        Some(10_000),
        None,
    )?;
    if let Err(e) = check_115_response_at(&cat_url, &cat_val) {
        if e.code == ErrorCode::AuthRequired || e.code == ErrorCode::RateLimited {
            return Err(e);
        }
        return Ok(None);
    }
    if let Some(name) = json_str(&cat_val, &["file_name"]) {
        let parent_id = cat_val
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
        return Ok(Some(CachedEntryMeta {
            id: entry_id.to_owned(),
            parent_id,
            name,
            is_dir: true,
            size: 0,
            modified_at: json_i64(&cat_val, &["utime", "ptime"]),
            pickcode: json_str(&cat_val, &["pick_code"]),
            sha1: None,
        }));
    }
    Ok(None)
}

fn parse_get_info_item(item: &Value, fallback_id: &str) -> Option<CachedEntryMeta> {
    let name = json_str(item, &["file_name", "n", "fn"])?;
    let id = json_str(item, &["file_id", "fid", "cid"]).unwrap_or_else(|| fallback_id.to_owned());
    let is_dir = json_str(item, &["file_category"])
        .map(|c| c == "0")
        .unwrap_or_else(|| {
            json_str(item, &["sha1", "sha"]).is_none()
                && json_u64(item, &["size", "file_size"]).unwrap_or(0) == 0
        });
    let parent_id = json_str(item, &["parent_id", "pid", "cid"]).filter(|p| p != &id);
    let size = if is_dir {
        0
    } else {
        json_u64(item, &["size", "file_size", "s"]).unwrap_or(0)
    };
    let modified_at = json_i64(item, &["utime", "te", "ptime"]);
    let pickcode = json_str(item, &["pick_code", "pc"]);
    let sha1 = json_str(item, &["sha1", "sha"]);
    Some(CachedEntryMeta {
        id,
        parent_id,
        name,
        is_dir,
        size,
        modified_at,
        pickcode,
        sha1,
    })
}

pub fn mkdir(
    cfg: &Drive115Config,
    parent_id: &str,
    name: &str,
) -> Result<CachedEntryMeta, ExtensionError> {
    let cookie = cfg.validated_cookie()?;
    let ua = cfg.effective_user_agent();
    let form = form_encode(&[("pid", parent_id), ("cname", name)]);
    let url = "https://webapi.115.com/files/add";
    let (val, _) = http_request_json_grouped(
        "POST",
        url,
        cookie_form_headers(&cookie, ua),
        Some(form.into_bytes()),
        Some(12_000),
        Some("write"),
    )?;
    check_115_response_at(url, &val)?;

    let cid = json_str(&val, &["cid", "file_id"])
        .or_else(|| val.get("data").and_then(|d| json_str(d, &["cid", "file_id"])))
        .ok_or_else(|| err_internal(format!("115 files/add missing cid: {val}")))?;
    Ok(CachedEntryMeta {
        id: cid,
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
    let cookie = cfg.validated_cookie()?;
    let ua = cfg.effective_user_agent();
    let form = form_encode(&[("pid", dest_parent_id), ("fid[0]", entry_id)]);
    let url = "https://webapi.115.com/files/move";
    let (val, _) = http_request_json_grouped(
        "POST",
        url,
        cookie_form_headers(&cookie, ua),
        Some(form.into_bytes()),
        Some(12_000),
        Some("write"),
    )?;
    check_115_response_at(url, &val)
}

pub fn rename_only(
    cfg: &Drive115Config,
    entry_id: &str,
    new_name: &str,
) -> Result<(), ExtensionError> {
    let cookie = cfg.validated_cookie()?;
    let ua = cfg.effective_user_agent();
    let key = format!("files_new_name[{entry_id}]");
    let form = form_encode(&[(&key, new_name)]);
    let url = "https://webapi.115.com/files/batch_rename";
    let (val, _) = http_request_json_grouped(
        "POST",
        url,
        cookie_form_headers(&cookie, ua),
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
    let cookie = cfg.validated_cookie()?;
    let ua = cfg.effective_user_agent();
    let mut owned_pairs: Vec<(String, String)> = Vec::with_capacity(entry_ids.len() + 1);
    owned_pairs.push(("pid".to_owned(), dest_parent_id.to_owned()));
    for (idx, id) in entry_ids.iter().enumerate() {
        owned_pairs.push((format!("fid[{idx}]"), id.clone()));
    }
    let borrowed: Vec<(&str, &str)> = owned_pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let form = form_encode(&borrowed);
    let url = "https://webapi.115.com/files/move";
    let (val, _) = http_request_json_grouped(
        "POST",
        url,
        cookie_form_headers(&cookie, ua),
        Some(form.into_bytes()),
        Some(60_000),
        Some("write"),
    )?;
    check_115_response_at(url, &val)
}

pub fn batch_rename(
    cfg: &Drive115Config,
    items: &[(String, String)],
) -> Result<Vec<(String, bool, Option<String>)>, ExtensionError> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let cookie = cfg.validated_cookie()?;
    let ua = cfg.effective_user_agent();
    let owned_pairs: Vec<(String, String)> = items
        .iter()
        .map(|(id, name)| (format!("files_new_name[{id}]"), name.clone()))
        .collect();
    let borrowed: Vec<(&str, &str)> = owned_pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let form = form_encode(&borrowed);
    let url = "https://webapi.115.com/files/batch_rename";
    let (val, _) = http_request_json_grouped(
        "POST",
        url,
        cookie_form_headers(&cookie, ua),
        Some(form.into_bytes()),
        Some(60_000),
        Some("write"),
    )?;
    check_115_response_at(url, &val)?;

    let confirmed_map = val
        .get("data")
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty());

    Ok(items
        .iter()
        .map(|(id, _)| {
            if let Some(map) = confirmed_map {
                if map.contains_key(id) {
                    (id.clone(), true, None)
                } else {
                    (
                        id.clone(),
                        false,
                        Some("115 batch_rename response did not confirm entry".to_owned()),
                    )
                }
            } else {
                (id.clone(), true, None)
            }
        })
        .collect())
}

pub fn remove_entry(cfg: &Drive115Config, entry_id: &str) -> Result<(), ExtensionError> {
    let cookie = cfg.validated_cookie()?;
    let ua = cfg.effective_user_agent();
    let form = form_encode(&[("fid[0]", entry_id), ("ignore_warn", "1")]);
    let url = "https://webapi.115.com/rb/delete";
    let (val, _) = http_request_json_grouped(
        "POST",
        url,
        cookie_form_headers(&cookie, ua),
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

/// Fetches a direct download URL using `proapi.115.com/app/chrome/downurl` (encrypted RSA+XOR),
/// merging any `Set-Cookie` headers returned by 115 into the proxy Cookie header.
/// Falls back to `webapi.115.com/files/download` if needed.
pub fn fetch_download_url(
    cfg: &Drive115Config,
    pickcode: &str,
    user_agent_override: Option<&str>,
) -> Result<CachedDownUrl, ExtensionError> {
    let cookie = cfg.validated_cookie()?;
    let ua = user_agent_override
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| cfg.effective_user_agent());

    let now_ms = host::now_ms();
    let now_sec = now_ms / 1000;
    let rand_key = derive_rand_key(now_ms);
    let payload = json!({ "pickcode": pickcode }).to_string();
    let encoded_data = m115_encode(payload.as_bytes(), &rand_key);

    let url = format!("https://proapi.115.com/app/chrome/downurl?t={now_sec}");
    let form = form_encode(&[("data", &encoded_data)]);
    let (val, resp) = http_request_json_grouped(
        "POST",
        &url,
        cookie_form_headers(&cookie, ua),
        Some(form.into_bytes()),
        Some(12_000),
        Some("playback"),
    )?;
    check_115_response_at(&url, &val)?;

    if let Some(cipher_b64) = val.get("data").and_then(Value::as_str) {
        let plain = m115_decode(cipher_b64, &rand_key).map_err(|e| {
            err_internal(format!("failed to decode 115 chrome/downurl response: {e}"))
        })?;
        let decoded: Value = serde_json::from_slice(&plain).map_err(|e| {
            err_internal(format!("invalid JSON inside 115 chrome/downurl response: {e}"))
        })?;
        if let Some(download_url) = extract_downurl_from_decoded(&decoded) {
            let merged_cookie = merge_set_cookies(&cookie, &resp.headers);
            return Ok(CachedDownUrl {
                url: download_url,
                cookie_header: Some(merged_cookie),
                user_agent: ua.to_owned(),
                expires_at_ms: now_ms + DOWNURL_CACHE_TTL_MS,
            });
        }
    }

    // Fallback for small files if `chrome/downurl` returned no URL.
    let fb_url = format!(
        "https://webapi.115.com/files/download?pickcode={}",
        url_encode(pickcode)
    );
    let (fb_val, fb_resp) = http_request_json_grouped(
        "GET",
        &fb_url,
        cookie_headers(&cookie, ua),
        None,
        Some(10_000),
        Some("playback"),
    )?;
    check_115_response_at(&fb_url, &fb_val)?;
    let dl = json_str(&fb_val, &["file_url"])
        .ok_or_else(|| err_not_found(t!("error.not_found", target = pickcode)))?;
    let merged_cookie = merge_set_cookies(&cookie, &fb_resp.headers);
    Ok(CachedDownUrl {
        url: dl,
        cookie_header: Some(merged_cookie),
        user_agent: ua.to_owned(),
        expires_at_ms: now_ms + DOWNURL_CACHE_TTL_MS,
    })
}

pub fn extract_downurl_from_decoded(decoded: &Value) -> Option<String> {
    if let Some(obj) = decoded.as_object() {
        for item in obj.values() {
            if let Some(url) = item
                .get("url")
                .and_then(|u| u.get("url").or(Some(u)))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
            {
                return Some(url.to_owned());
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
pub enum LifeEvent {
    Upserted(CachedEntryMeta),
    Removed(String),
}

#[derive(Debug, Clone)]
pub struct LifeEventRecord {
    pub event: LifeEvent,
    #[allow(dead_code)]
    pub dedup_key: String,
    #[allow(dead_code)]
    pub event_time_sec: i64,
}

/// Queries one page of the 115 life behavior stream for incremental changes since `begin_time_sec`.
/// Uses `proapi.115.com/android/behavior/detail` (primary) and falls back to
/// `webapi.115.com/behavior/detail` on non-auth/non-rate-limit errors.
/// Returns `(records, max_event_time_sec, has_more)`.
pub fn fetch_life_events(
    cfg: &Drive115Config,
    begin_time_sec: i64,
    _end_time_sec: i64,
    offset: usize,
) -> Result<(Vec<LifeEventRecord>, i64, bool), ExtensionError> {
    let cookie = cfg.validated_cookie()?;
    let ua = cfg.effective_user_agent();

    let primary_url = format!(
        "https://proapi.115.com/android/behavior/detail?limit={LIFE_PAGE_LIMIT}&offset={offset}"
    );
    let primary_res = http_request_json_grouped(
        "GET",
        &primary_url,
        cookie_headers(&cookie, ua),
        None,
        Some(25_000),
        Some("life"),
    )
    .and_then(|(val, _)| {
        check_115_response_at(&primary_url, &val)?;
        Ok(val)
    });

    let val = match primary_res {
        Ok(val) => val,
        Err(e) if e.code == ErrorCode::AuthRequired || e.code == ErrorCode::RateLimited => {
            return Err(e);
        }
        Err(_) => {
            let fallback_url = format!(
                "https://webapi.115.com/behavior/detail?limit={LIFE_PAGE_LIMIT}&offset={offset}"
            );
            let (fb_val, _) = http_request_json_grouped(
                "GET",
                &fallback_url,
                cookie_headers(&cookie, ua),
                None,
                Some(25_000),
                Some("life"),
            )?;
            check_115_response_at(&fallback_url, &fb_val)?;
            fb_val
        }
    };

    Ok(parse_life_events_page(&val, begin_time_sec, offset))
}

/// Parses one reverse-chronological page from `behavior/detail` into `(records, max_ts, has_more)`.
/// Stops scanning as soon as an event older than `begin_time_sec` is reached.
pub fn parse_life_events_page(
    val: &Value,
    begin_time_sec: i64,
    offset: usize,
) -> (Vec<LifeEventRecord>, i64, bool) {
    let data = val.get("data");
    let list = data
        .and_then(|d| d.get("list"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let mut events = Vec::new();
    let mut seen_file_ids = std::collections::HashSet::new();
    let mut max_ts = begin_time_sec;
    let mut reached_cutoff = false;

    for item in list {
        // 115 `behavior/detail` returns events sorted descending by `create_time` (the time the
        // action occurred). `update_time` can reflect an older file modification time, so reading
        // `update_time` first would prematurely trigger the cutoff and drop fresh delete/move
        // events on older files or folders.
        let ev_time = json_i64(item, &["create_time", "update_time"]).unwrap_or(0);
        if ev_time > 0 && ev_time < begin_time_sec {
            reached_cutoff = true;
            break;
        }
        if ev_time > max_ts {
            max_ts = ev_time;
        }
        let record_ts = if ev_time > 0 { ev_time } else { begin_time_sec };
        if let Some(ev) = parse_life_event(item) {
            let ev_type = json_i64(item, &["type"]).unwrap_or(0);
            let event_id = json_str(item, &["id"]).unwrap_or_default();
            let fid = match &ev {
                LifeEvent::Upserted(m) => m.id.as_str(),
                LifeEvent::Removed(id) => id.as_str(),
            };
            // Because `list` is newest-first, keeping the first seen event per `file_id` retains
            // the latest state/deletion for each item on the page.
            if !seen_file_ids.insert(fid.to_owned()) {
                continue;
            }
            let dedup_key = if !event_id.is_empty() {
                format!("id:{event_id}")
            } else {
                format!("t:{ev_type}:f:{fid}:ts:{record_ts}")
            };
            events.push(LifeEventRecord {
                event: ev,
                dedup_key,
                event_time_sec: record_ts,
            });
        }
    }

    // Emit in chronological order (oldest -> newest) so folder creation precedes child events.
    events.reverse();

    let next_page_hint = data.and_then(|d| d.get("next_page")).map(|v| match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_u64().unwrap_or(0) != 0,
        Value::String(s) => matches!(s.trim(), "1" | "true" | "True"),
        _ => false,
    });
    let total_count = data
        .and_then(|d| json_u64(d, &["count"]))
        .map(|c| c as usize);

    let has_more = if reached_cutoff || list.is_empty() {
        false
    } else if let Some(np) = next_page_hint {
        np && list.len() >= LIFE_PAGE_LIMIT
    } else if let Some(count) = total_count {
        offset.saturating_add(list.len()) < count && list.len() >= LIFE_PAGE_LIMIT
    } else {
        list.len() >= LIFE_PAGE_LIMIT
    };

    (events, max_ts, has_more)
}

/// Converts a raw 115 life behavior event record into a VFS `LifeEvent`.
pub fn parse_life_event(item: &Value) -> Option<LifeEvent> {
    let ev_type = json_i64(item, &["type"]).unwrap_or(0);
    let file_id = json_str(item, &["file_id", "fid", "cid"])?;
    if file_id == "0" {
        return None;
    }

    // 115 life event types:
    // 16: legacy delete, 22: delete_file (file or folder)
    if matches!(ev_type, 16 | 22) {
        return Some(LifeEvent::Removed(file_id));
    }

    // Mutation upsert events:
    // 1: upload_image_file, 2: upload_file, 5: move_image_file, 6: move_file,
    // 14: receive_files, 17: new_folder, 18: copy_folder, 20: folder_rename,
    // 23: copy_file, 24: file_rename
    if matches!(ev_type, 1 | 2 | 5 | 6 | 14 | 17 | 18 | 20 | 23 | 24) {
        let name = json_str(item, &["file_name", "n"])?;
        let parent_id = json_str(item, &["parent_id", "pid"]);
        let is_dir = matches!(ev_type, 17 | 18 | 20)
            || json_str(item, &["file_category"])
                .map(|c| c == "0")
                .unwrap_or(false);
        let size = if is_dir {
            0
        } else {
            json_u64(item, &["file_size", "size"]).unwrap_or(0)
        };
        let modified_at = json_i64(item, &["update_time", "create_time"]);
        let pickcode = json_str(item, &["pick_code", "pc"]);
        let sha1 = json_str(item, &["sha1", "sha"]);
        return Some(LifeEvent::Upserted(CachedEntryMeta {
            id: file_id,
            parent_id,
            name,
            is_dir,
            size,
            modified_at,
            pickcode,
            sha1,
        }));
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_downurl_from_decoded_chrome_payload() {
        let decoded = json!({
            "2938475612": {
                "file_name": "Movie.mkv",
                "file_size": 12345,
                "pick_code": "ab12",
                "url": {
                    "client": 1,
                    "url": "https://cdnfhnfile.115cdn.net/path/to/Movie.mkv?k=xyz"
                }
            }
        });
        assert_eq!(
            extract_downurl_from_decoded(&decoded).as_deref(),
            Some("https://cdnfhnfile.115cdn.net/path/to/Movie.mkv?k=xyz")
        );
    }

    #[test]
    fn parses_life_upsert_and_delete_events() {
        let up = json!({
            "type": 14,
            "file_id": "556677",
            "parent_id": "100",
            "file_name": "NewEp.mkv",
            "file_category": "1",
            "file_size": "2048",
            "pick_code": "pk55",
            "sha1": "AABB",
            "update_time": 1720000010
        });
        match parse_life_event(&up) {
            Some(LifeEvent::Upserted(meta)) => {
                assert_eq!(meta.id, "556677");
                assert_eq!(meta.parent_id.as_deref(), Some("100"));
                assert!(!meta.is_dir);
                assert_eq!(meta.size, 2048);
            }
            other => panic!("expected Upserted, got {other:?}"),
        }

        let rename = json!({
            "type": 24,
            "file_id": "556678",
            "parent_id": "100",
            "file_name": "Renamed.mkv",
            "file_category": "1",
            "file_size": "4096",
            "update_time": 1720000015
        });
        assert!(matches!(parse_life_event(&rename), Some(LifeEvent::Upserted(m)) if m.name == "Renamed.mkv" && !m.is_dir));

        let mkdir = json!({
            "type": 17,
            "file_id": "556679",
            "parent_id": "100",
            "file_name": "Season 1",
            "update_time": 1720000016
        });
        assert!(matches!(parse_life_event(&mkdir), Some(LifeEvent::Upserted(m)) if m.is_dir));

        // Browse events (e.g. type=7 browse_image) must be ignored.
        let browse = json!({
            "type": 7,
            "file_id": "556680",
            "parent_id": "100",
            "file_name": "poster.jpg",
            "update_time": 1720000018
        });
        assert!(parse_life_event(&browse).is_none());

        let del = json!({
            "type": 22,
            "file_id": "556677",
            "update_time": 1720000020
        });
        match parse_life_event(&del) {
            Some(LifeEvent::Removed(id)) => assert_eq!(id, "556677"),
            other => panic!("expected Removed, got {other:?}"),
        }
    }

    #[test]
    fn parses_life_events_page_and_stops_at_time_cutoff() {
        let payload = json!({
            "state": true,
            "data": {
                "count": 500,
                "next_page": true,
                "list": [
                    {
                        "id": "9003",
                        "type": 2,
                        "file_id": "f3",
                        "parent_id": "p1",
                        "file_name": "Newest.mkv",
                        "file_category": "1",
                        "file_size": "1024",
                        "update_time": 1720000200
                    },
                    {
                        "id": "9002",
                        "type": 7,
                        "file_id": "f2",
                        "parent_id": "p1",
                        "file_name": "BrowseOnly.jpg",
                        "update_time": 1720000150
                    },
                    {
                        "id": "9001",
                        "type": 22,
                        "file_id": "f1",
                        "update_time": 1720000050
                    }
                ]
            }
        });
        // Watermark at 1720000100: keeps f3 (200), ignores browse f2 (150), stops at f1 (50) -> has_more = false.
        let (events, max_ts, has_more) = parse_life_events_page(&payload, 1720000100, 0);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].dedup_key, "id:9003");
        assert_eq!(max_ts, 1720000200);
        assert!(!has_more);
    }

    #[test]
    fn life_page_prefers_create_time_over_stale_update_time_for_deletes() {
        let payload = json!({
            "state": true,
            "data": {
                "count": 3,
                "next_page": false,
                "list": [
                    {
                        "id": "9103",
                        "type": 22,
                        "file_id": "3582321946672498654",
                        "create_time": 1720000200,
                        "update_time": 1710000000
                    },
                    {
                        "id": "9102",
                        "type": 22,
                        "cid": "998877",
                        "create_time": 1720000180,
                        "update_time": 1710000000
                    },
                    {
                        "id": "9101",
                        "type": 2,
                        "file_id": "old_file",
                        "file_name": "Old.mkv",
                        "create_time": 1720000050,
                        "update_time": 1720000050
                    }
                ]
            }
        });
        let (events, max_ts, has_more) = parse_life_events_page(&payload, 1720000100, 0);
        assert_eq!(events.len(), 2);
        assert!(matches!(&events[0].event, LifeEvent::Removed(id) if id == "998877"));
        assert!(matches!(&events[1].event, LifeEvent::Removed(id) if id == "3582321946672498654"));
        assert_eq!(max_ts, 1720000200);
        assert!(!has_more);
    }

    #[test]
    fn life_page_keeps_latest_event_per_file_in_chronological_order() {
        let payload = json!({
            "state": true,
            "data": {
                "count": 4,
                "next_page": false,
                "list": [
                    {
                        "id": "9204",
                        "type": 22,
                        "file_id": "f_del",
                        "create_time": 1720000220
                    },
                    {
                        "id": "9203",
                        "type": 24,
                        "file_id": "f_ren",
                        "parent_id": "p1",
                        "file_name": "Final.mkv",
                        "file_category": "1",
                        "create_time": 1720000210
                    },
                    {
                        "id": "9202",
                        "type": 2,
                        "file_id": "f_del",
                        "parent_id": "p1",
                        "file_name": "Temp.mkv",
                        "file_category": "1",
                        "create_time": 1720000205
                    },
                    {
                        "id": "9201",
                        "type": 24,
                        "file_id": "f_ren",
                        "parent_id": "p1",
                        "file_name": "Mid.mkv",
                        "file_category": "1",
                        "create_time": 1720000200
                    }
                ]
            }
        });
        let (events, max_ts, has_more) = parse_life_events_page(&payload, 1720000100, 0);
        assert_eq!(events.len(), 2);
        assert!(matches!(
            &events[0].event,
            LifeEvent::Upserted(m) if m.id == "f_ren" && m.name == "Final.mkv"
        ));
        assert!(matches!(&events[1].event, LifeEvent::Removed(id) if id == "f_del"));
        assert_eq!(max_ts, 1720000220);
        assert!(!has_more);
    }

    #[test]
    fn parses_ancestor_paths_with_and_without_self_at_tail() {
        let paths = vec![
            json!({"file_id": "0", "file_name": "根目录"}),
            json!({"file_id": "10", "file_name": "国产电视剧"}),
            json!({"file_id": "20", "file_name": "狂飙"}),
        ];
        // Self not in paths -> appended
        let chain = parse_paths_ancestors(&paths, "30", Some("Season 1"), Some(100), None);
        assert_eq!(chain.len(), 3);
        assert_eq!(chain[0].id, "10");
        assert_eq!(chain[0].parent_id.as_deref(), Some("0"));
        assert_eq!(chain[1].id, "20");
        assert_eq!(chain[1].parent_id.as_deref(), Some("10"));
        assert_eq!(chain[2].id, "30");
        assert_eq!(chain[2].parent_id.as_deref(), Some("20"));
        assert_eq!(chain[2].name, "Season 1");

        // Self already at tail (webapi/files `path` format using `cid` and `name`) -> not duplicated
        let web_paths = vec![
            json!({"cid": "0", "name": "根目录"}),
            json!({"cid": "3397", "name": "media", "pid": "0"}),
            json!({"cid": "3398", "name": "国漫", "pid": "3397"}),
            json!({"cid": "3511", "name": "Season 1", "pid": "3398"}),
        ];
        let chain2 = parse_paths_ancestors(&web_paths, "3511", None, None, None);
        assert_eq!(chain2.len(), 3);
        assert_eq!(chain2[0].id, "3397");
        assert_eq!(chain2[2].id, "3511");
        assert_eq!(chain2[2].parent_id.as_deref(), Some("3398"));
        assert_eq!(chain2[2].name, "Season 1");
    }

    #[test]
    fn parses_downfolders_response_payload() {
        let payload = json!({
            "state": true,
            "errno": 0,
            "data": {
                "count": 2,
                "has_next_page": false,
                "list": [
                    {"fid": "3398026366539530104", "fn": "剑来 (2024)", "pid": "3398026366430478197"},
                    {"fid": "3398026366615027581", "fn": "Season 2", "pid": "3398026366539530104"}
                ]
            }
        });
        let (dirs, has_next) = parse_downfolders_response(&payload);
        assert!(!has_next);
        assert_eq!(dirs.len(), 2);
        assert!(dirs[0].is_dir);
        assert_eq!(dirs[0].id, "3398026366539530104");
        assert_eq!(dirs[0].parent_id.as_deref(), Some("3398026366430478197"));
        assert_eq!(dirs[0].name, "剑来 (2024)");
        assert_eq!(dirs[1].id, "3398026366615027581");
        assert_eq!(dirs[1].parent_id.as_deref(), Some("3398026366539530104"));
        assert_eq!(dirs[1].name, "Season 2");
    }
}
