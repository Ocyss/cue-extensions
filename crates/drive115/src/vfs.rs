//! Cue VFS (`StorageGuest`) implementation for 115 Cloud Drive.

use std::collections::BTreeMap;

use cue_extension_sdk::{
    BatchItemResult, BatchRenameItem, ChangeBatch, ChangeEvent, ChangeItem, Entry, ListPage,
    PlaybackRequest, PlaybackTarget, ProxyTarget, RedirectTarget,
    prelude::{
        ErrorCode, ExtensionError, Header, HttpRequest, err, err_invalid, err_not_found, host,
        kv_get_json, kv_set_json, kv_set_json_ttl, log_warn, t,
    },
};

use crate::{
    api::{cookie, open},
    config::{Drive115Config, PlaybackMode, WatchMode},
    model::{CachedDownUrl, CachedEntryMeta, ROOT_ID, root_entry},
};

const MAX_READ_BYTES: u32 = 8 * 1024 * 1024;
const PICKCODE_SHARDS: usize = 16;
const PICKCODE_SHARD_CAP: usize = 512;
const DIR_PICKCODE_SHARDS: usize = 8;
const DIR_PICKCODE_SHARD_CAP: usize = 512;
const LIFE_RESCAN_MAX_AGE_SEC: i64 = 7 * 24 * 3600;
/// Look back 60s when polling `behavior/detail` so delayed server-side writes at the
/// boundary second are never missed. Do NOT suppress events with an instance-global KV cache:
/// multiple projections (e.g. library + inbox) can share one `drive115` instance with independent
/// cursors, and Cue's incremental event applier is idempotent for overlap re-deliveries.
const LIFE_OVERLAP_SEC: i64 = 60;
const KV_DL_PREFIX: &str = "dl.v2.";
const LIFE_PAGE_SIZE: usize = 100;

fn fnv1a_64(s: &str) -> u64 {
    let mut h: u64 = 14695981039346656037;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(1099511628211);
    }
    h
}

fn pickcode_shard_index(entry_id: &str) -> usize {
    (fnv1a_64(entry_id) as usize) % PICKCODE_SHARDS
}

fn dir_pickcode_shard_index(entry_id: &str) -> usize {
    (fnv1a_64(entry_id) as usize) % DIR_PICKCODE_SHARDS
}

fn write_pickcode_shards(
    prefix: &str,
    cap: usize,
    grouped: BTreeMap<usize, Vec<(&str, &str)>>,
) {
    for (shard, pairs) in grouped {
        let key = format!("{prefix}{shard}");
        let mut map: BTreeMap<String, String> = kv_get_json(&key).unwrap_or_default();
        let mut changed = false;
        for (id, pc) in pairs {
            if map.get(id).map(String::as_str) != Some(pc) {
                map.insert(id.to_owned(), pc.to_owned());
                changed = true;
            }
        }
        if !changed {
            continue;
        }
        while map.len() > cap {
            let Some(first_key) = map.keys().next().cloned() else {
                break;
            };
            map.remove(&first_key);
        }
        let _ = kv_set_json(&key, &map);
    }
}

/// Caches pickcodes for both files (`pc.s.*`) and directories (`dpc.s.*`) in separate shards so
/// high-volume file scans never evict partition directory pickcodes needed by `downfolders`.
fn cache_pickcodes(entries: &[CachedEntryMeta]) {
    let mut file_grouped: BTreeMap<usize, Vec<(&str, &str)>> = BTreeMap::new();
    let mut dir_grouped: BTreeMap<usize, Vec<(&str, &str)>> = BTreeMap::new();
    for entry in entries {
        let Some(pc) = entry.pickcode.as_deref().filter(|s| !s.is_empty()) else {
            continue;
        };
        if entry.is_dir {
            dir_grouped
                .entry(dir_pickcode_shard_index(&entry.id))
                .or_default()
                .push((entry.id.as_str(), pc));
        } else {
            file_grouped
                .entry(pickcode_shard_index(&entry.id))
                .or_default()
                .push((entry.id.as_str(), pc));
        }
    }
    write_pickcode_shards("pc.s.", PICKCODE_SHARD_CAP, file_grouped);
    write_pickcode_shards("dpc.s.", DIR_PICKCODE_SHARD_CAP, dir_grouped);
}

fn lookup_cached_pickcode(entry_id: &str) -> Option<String> {
    let key = format!("pc.s.{}", pickcode_shard_index(entry_id));
    let map: BTreeMap<String, String> = kv_get_json(&key)?;
    map.get(entry_id).cloned()
}

fn lookup_cached_dir_pickcode(dir_id: &str) -> Option<String> {
    let key = format!("dpc.s.{}", dir_pickcode_shard_index(dir_id));
    let map: BTreeMap<String, String> = kv_get_json(&key)?;
    map.get(dir_id).cloned()
}

fn ensure_pickcode(cfg: &Drive115Config, entry_id: &str) -> Result<String, ExtensionError> {
    if let Some(pc) = lookup_cached_pickcode(entry_id) {
        return Ok(pc);
    }
    let meta = stat_meta(cfg, entry_id)?
        .ok_or_else(|| err_not_found(t!("error.not_found", target = entry_id)))?;
    if meta.is_dir {
        return Err(err_invalid("cannot read or play a directory"));
    }
    if let Some(pc) = meta.pickcode.clone().filter(|s| !s.is_empty()) {
        cache_pickcodes(&[meta]);
        return Ok(pc);
    }
    Err(err_not_found(t!("error.not_found", target = entry_id)))
}

fn ensure_dir_pickcode(
    cfg: &Drive115Config,
    dir_id: &str,
) -> Result<Option<String>, ExtensionError> {
    if dir_id == ROOT_ID || dir_id.trim().is_empty() {
        return Ok(None);
    }
    if let Some(pc) = lookup_cached_dir_pickcode(dir_id) {
        return Ok(Some(pc));
    }
    let Some(meta) = stat_meta(cfg, dir_id)? else {
        return Ok(None);
    };
    let pc = meta.pickcode.clone().filter(|s| !s.is_empty());
    if pc.is_some() {
        cache_pickcodes(&[meta]);
    }
    Ok(pc)
}

fn ua_fingerprint(ua: &str) -> u64 {
    fnv1a_64(ua)
}

fn dl_cache_key(entry_id: &str, ua: &str) -> String {
    format!("{KV_DL_PREFIX}{entry_id}.{:016x}", ua_fingerprint(ua))
}

fn resolve_download(
    cfg: &Drive115Config,
    entry_id: &str,
    user_agent_override: Option<&str>,
) -> Result<CachedDownUrl, ExtensionError> {
    let target_ua = user_agent_override
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| cfg.effective_user_agent());
    let now_ms = host::now_ms();
    let cache_key = dl_cache_key(entry_id, target_ua);
    if let Some(cached) = kv_get_json::<CachedDownUrl>(&cache_key)
        && cached.expires_at_ms > now_ms + 60_000
        && cached.user_agent == target_ua
    {
        return Ok(cached);
    }

    let pickcode = ensure_pickcode(cfg, entry_id)?;
    let fresh = if cfg.auth_mode_enum().is_open() {
        open::fetch_download_url(cfg, &pickcode, Some(target_ua))?
    } else {
        cookie::fetch_download_url(cfg, &pickcode, Some(target_ua))?
    };
    let ttl_ms = fresh.expires_at_ms.saturating_sub(host::now_ms()).max(0) as u64;
    if ttl_ms > 0 {
        let _ = kv_set_json_ttl(&cache_key, &fresh, ttl_ms);
    }
    Ok(fresh)
}

fn list_dir_page_raw(
    cfg: &Drive115Config,
    parent_id: &str,
    offset: usize,
) -> Result<(Vec<CachedEntryMeta>, Option<usize>), ExtensionError> {
    let (items, next_offset) = if cfg.auth_mode_enum().is_open() {
        open::list_dir_page(cfg, parent_id, offset)?
    } else {
        cookie::list_dir_page(cfg, parent_id, offset)?
    };
    cache_pickcodes(&items);
    Ok((items, next_offset))
}

fn stat_meta(cfg: &Drive115Config, entry_id: &str) -> Result<Option<CachedEntryMeta>, ExtensionError> {
    if entry_id == ROOT_ID {
        return Ok(Some(CachedEntryMeta {
            id: ROOT_ID.to_owned(),
            parent_id: None,
            name: String::new(),
            is_dir: true,
            size: 0,
            modified_at: None,
            pickcode: None,
            sha1: None,
        }));
    }
    let meta = if cfg.auth_mode_enum().is_open() {
        open::stat_entry(cfg, entry_id)?
    } else {
        cookie::stat_entry(cfg, entry_id)?
    };
    if let Some(ref m) = meta {
        cache_pickcodes(std::slice::from_ref(m));
    }
    Ok(meta)
}

fn validate_write_allowed(cfg: &Drive115Config) -> Result<(), ExtensionError> {
    if cfg.read_only {
        return Err(err(ErrorCode::PermissionDenied, t!("error.read_only")));
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<(), ExtensionError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." || trimmed.contains(['/', '\\']) {
        return Err(err_invalid(format!("invalid entry name: {name}")));
    }
    Ok(())
}

pub fn root() -> Result<Entry, ExtensionError> {
    Ok(root_entry())
}

pub fn resolve_path(path: String) -> Result<Entry, ExtensionError> {
    let normalized = path.trim().replace('\\', "/");
    let stripped = normalized.trim_matches('/');
    if stripped.is_empty() {
        return Ok(root_entry());
    }

    let cfg = Drive115Config::load()?;
    // Fast path for Cookie mode directories via `webapi.115.com/files/getid`.
    // Propagate rate-limit / auth / network errors immediately instead of falling back to
    // a multi-request `list_dir` walk that would amplify WAF triggers.
    if !cfg.auth_mode_enum().is_open() {
        match cookie::resolve_dir_id_by_path(&cfg, &format!("/{stripped}")) {
            Ok(Some(cid)) => {
                if let Some(meta) = stat_meta(&cfg, &cid)? {
                    return Ok(meta.to_wit_entry());
                }
            }
            Ok(None) => {}
            Err(e) => return Err(e),
        }
    }

    // Segment-by-segment walk from root ("0") for files or Open API mode.
    let segments: Vec<&str> = stripped.split('/').filter(|s| !s.is_empty()).collect();
    let mut current_id = ROOT_ID.to_owned();
    let mut current_meta: Option<CachedEntryMeta> = None;

    for (idx, seg) in segments.iter().enumerate() {
        let is_last = idx + 1 == segments.len();
        let mut offset = 0usize;
        let mut found: Option<CachedEntryMeta> = None;
        loop {
            let (items, next_offset) = list_dir_page_raw(&cfg, &current_id, offset)?;
            if let Some(hit) = items.into_iter().find(|e| {
                e.name == *seg && (is_last || e.is_dir)
            }) {
                found = Some(hit);
                break;
            }
            match next_offset {
                Some(next) if next > offset => offset = next,
                _ => break,
            }
        }
        let hit = found.ok_or_else(|| err_not_found(t!("error.not_found", target = path)))?;
        current_id = hit.id.clone();
        current_meta = Some(hit);
    }

    match current_meta {
        Some(meta) => Ok(meta.to_wit_entry()),
        None => Ok(root_entry()),
    }
}

pub fn stat(entry_id: String) -> Result<Option<Entry>, ExtensionError> {
    if entry_id == ROOT_ID {
        return Ok(Some(root_entry()));
    }
    let cfg = Drive115Config::load()?;
    Ok(stat_meta(&cfg, &entry_id)?.map(|m| m.to_wit_entry()))
}

pub fn list_dir(parent_id: String, cursor: Option<String>) -> Result<ListPage, ExtensionError> {
    let cfg = Drive115Config::load()?;
    let offset = cursor
        .as_deref()
        .and_then(|c| c.strip_prefix("off:"))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let (items, next_offset) = list_dir_page_raw(&cfg, &parent_id, offset)?;
    Ok(ListPage {
        entries: items.iter().map(CachedEntryMeta::to_wit_entry).collect(),
        next_cursor: next_offset.map(|n| format!("off:{n}")),
    })
}

/// Internal opaque cursor state machine for `list_subtree_flat`:
/// - Phase 1 (Dirs): preloads the directory tree (`downfolders` in Cookie mode, `nf=1` in OpenAPI)
///   so the host builds the directory index in ~1 request with 0 per-file ancestor lookups.
/// - Phase 2 (Files): streams flat recursive file pages (`show_dir=0&cur=0`) with count drift guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlatCursor {
    Initial,
    CookieDirsPage(usize),
    OpenDirsPage(usize),
    FilesPage {
        offset: usize,
        prev_count: Option<usize>,
    },
}

pub fn parse_flat_cursor(raw: Option<&str>) -> FlatCursor {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return FlatCursor::Initial;
    };
    if let Some(page_s) = s.strip_prefix("dirs:") {
        let page = page_s.parse::<usize>().unwrap_or(1).max(1);
        return FlatCursor::CookieDirsPage(page);
    }
    if let Some(off_s) = s.strip_prefix("odirs:") {
        let offset = off_s.parse::<usize>().unwrap_or(0);
        return FlatCursor::OpenDirsPage(offset);
    }
    let rest = s
        .strip_prefix("files:off:")
        .or_else(|| s.strip_prefix("off:"))
        .unwrap_or(s);
    if let Some((off_s, cnt_s)) = rest.split_once(":cnt:") {
        let offset = off_s.parse::<usize>().unwrap_or(0);
        let prev_count = cnt_s.parse::<usize>().ok();
        FlatCursor::FilesPage { offset, prev_count }
    } else {
        FlatCursor::FilesPage {
            offset: rest.parse::<usize>().unwrap_or(0),
            prev_count: None,
        }
    }
}

fn fetch_flat_files_page(
    cfg: &Drive115Config,
    root_id: &str,
    offset: usize,
    prev_count: Option<usize>,
) -> Result<ListPage, ExtensionError> {
    let (items, next) = if cfg.auth_mode_enum().is_open() {
        open::list_subtree_flat_page(cfg, root_id, offset, prev_count)?
    } else {
        cookie::list_subtree_flat_page(cfg, root_id, offset, prev_count)?
    };
    cache_pickcodes(&items);
    Ok(ListPage {
        entries: items.iter().map(CachedEntryMeta::to_wit_entry).collect(),
        next_cursor: next.map(|(n, cnt)| format!("files:off:{n}:cnt:{cnt}")),
    })
}

pub fn list_subtree_flat(
    root_id: String,
    cursor: Option<String>,
) -> Result<ListPage, ExtensionError> {
    let cfg = Drive115Config::load()?;
    let is_open = cfg.auth_mode_enum().is_open();

    match parse_flat_cursor(cursor.as_deref()) {
        FlatCursor::Initial => {
            if !is_open {
                match ensure_dir_pickcode(&cfg, &root_id) {
                    Ok(Some(pc)) => match cookie::list_subtree_dirs_page(&cfg, &pc, 1) {
                        Ok((dirs, next_page)) => {
                            cache_pickcodes(&dirs);
                            if let Some(p) = next_page {
                                return Ok(ListPage {
                                    entries: dirs.iter().map(CachedEntryMeta::to_wit_entry).collect(),
                                    next_cursor: Some(format!("dirs:{p}")),
                                });
                            }
                            if !dirs.is_empty() {
                                return Ok(ListPage {
                                    entries: dirs.iter().map(CachedEntryMeta::to_wit_entry).collect(),
                                    next_cursor: Some("files:off:0".to_owned()),
                                });
                            }
                            // No subdirectories under `root_id`; proceed straight to files page 0.
                        }
                        Err(e)
                            if e.code == ErrorCode::AuthRequired
                                || e.code == ErrorCode::RateLimited =>
                        {
                            return Err(e);
                        }
                        Err(e) => {
                            log_warn(format!(
                                "115 downfolders preload failed for {root_id}; falling back to flat files + resolve_ancestors: {}",
                                e.message
                            ));
                        }
                    },
                    Ok(None) => {}
                    Err(e)
                        if e.code == ErrorCode::AuthRequired
                            || e.code == ErrorCode::RateLimited =>
                    {
                        return Err(e);
                    }
                    Err(e) => {
                        log_warn(format!(
                            "115 dir pickcode lookup failed for {root_id}; falling back to flat files: {}",
                            e.message
                        ));
                    }
                }
            } else {
                // OpenAPI mode: preload immediate 2nd-level subdirectories via `nf=1` so movie
                // partitions have 100% of their directories indexed in 1 call before streaming files.
                match open::list_immediate_dirs_page(&cfg, &root_id, 0) {
                    Ok((dirs, next_off)) => {
                        cache_pickcodes(&dirs);
                        if let Some(off) = next_off {
                            return Ok(ListPage {
                                entries: dirs.iter().map(CachedEntryMeta::to_wit_entry).collect(),
                                next_cursor: Some(format!("odirs:{off}")),
                            });
                        }
                        if !dirs.is_empty() {
                            return Ok(ListPage {
                                entries: dirs.iter().map(CachedEntryMeta::to_wit_entry).collect(),
                                next_cursor: Some("files:off:0".to_owned()),
                            });
                        }
                    }
                    Err(e)
                        if e.code == ErrorCode::AuthRequired
                            || e.code == ErrorCode::RateLimited =>
                    {
                        return Err(e);
                    }
                    Err(e) => {
                        log_warn(format!(
                            "115 open nf=1 dir preload failed for {root_id}; falling back to flat files: {}",
                            e.message
                        ));
                    }
                }
            }
            fetch_flat_files_page(&cfg, &root_id, 0, None)
        }
        FlatCursor::CookieDirsPage(page) => {
            if let Ok(Some(pc)) = ensure_dir_pickcode(&cfg, &root_id) {
                match cookie::list_subtree_dirs_page(&cfg, &pc, page) {
                    Ok((dirs, next_page)) => {
                        cache_pickcodes(&dirs);
                        let next_cursor = next_page
                            .map(|p| format!("dirs:{p}"))
                            .or_else(|| Some("files:off:0".to_owned()));
                        return Ok(ListPage {
                            entries: dirs.iter().map(CachedEntryMeta::to_wit_entry).collect(),
                            next_cursor,
                        });
                    }
                    Err(e)
                        if e.code == ErrorCode::AuthRequired
                            || e.code == ErrorCode::RateLimited =>
                    {
                        return Err(e);
                    }
                    Err(e) => {
                        log_warn(format!(
                            "115 downfolders page {page} failed for {root_id}; transitioning to files: {}",
                            e.message
                        ));
                    }
                }
            }
            fetch_flat_files_page(&cfg, &root_id, 0, None)
        }
        FlatCursor::OpenDirsPage(offset) => match open::list_immediate_dirs_page(&cfg, &root_id, offset) {
            Ok((dirs, next_off)) => {
                cache_pickcodes(&dirs);
                let next_cursor = next_off
                    .map(|o| format!("odirs:{o}"))
                    .or_else(|| Some("files:off:0".to_owned()));
                Ok(ListPage {
                    entries: dirs.iter().map(CachedEntryMeta::to_wit_entry).collect(),
                    next_cursor,
                })
            }
            Err(e) if e.code == ErrorCode::AuthRequired || e.code == ErrorCode::RateLimited => {
                Err(e)
            }
            Err(e) => {
                log_warn(format!(
                    "115 open nf=1 page offset={offset} failed for {root_id}; transitioning to files: {}",
                    e.message
                ));
                fetch_flat_files_page(&cfg, &root_id, 0, None)
            }
        },
        FlatCursor::FilesPage { offset, prev_count } => {
            fetch_flat_files_page(&cfg, &root_id, offset, prev_count)
        }
    }
}

pub fn resolve_ancestors(entry_id: String) -> Result<Vec<Entry>, ExtensionError> {
    if entry_id == ROOT_ID || entry_id.trim().is_empty() {
        return Ok(Vec::new());
    }
    let cfg = Drive115Config::load()?;
    let chain = if cfg.auth_mode_enum().is_open() {
        open::resolve_ancestors(&cfg, &entry_id)?
    } else {
        cookie::resolve_ancestors(&cfg, &entry_id)?
    };
    Ok(chain.iter().map(CachedEntryMeta::to_wit_entry).collect())
}

pub fn read_bytes(entry_id: String, offset: u64, limit: u32) -> Result<Vec<u8>, ExtensionError> {
    if entry_id == ROOT_ID {
        return Err(err_invalid("cannot read bytes of root directory"));
    }
    if limit == 0 {
        return Ok(Vec::new());
    }
    let cfg = Drive115Config::load()?;
    let dl = resolve_download(&cfg, &entry_id, None)?;
    let clamped_limit = limit.min(MAX_READ_BYTES);
    let end = offset.saturating_add(u64::from(clamped_limit)).saturating_sub(1);

    let mut headers = vec![
        Header {
            name: "user-agent".to_owned(),
            value: dl.user_agent.clone(),
        },
        Header {
            name: "range".to_owned(),
            value: format!("bytes={offset}-{end}"),
        },
    ];
    if let Some(cookie) = dl.cookie_header.as_deref().filter(|s| !s.is_empty()) {
        headers.push(Header {
            name: "cookie".to_owned(),
            value: cookie.to_owned(),
        });
    }

    let resp = host::http_fetch(&HttpRequest {
        method: "GET".to_owned(),
        url: dl.url,
        headers,
        body: None,
        timeout_ms: Some(20_000),
    })?;

    if resp.status == 416 {
        return Ok(Vec::new());
    }
    if resp.status == 206 {
        return Ok(resp.body);
    }
    if resp.status == 200 {
        let start = (offset as usize).min(resp.body.len());
        let slice_end = start.saturating_add(clamped_limit as usize).min(resp.body.len());
        return Ok(resp.body[start..slice_end].to_vec());
    }
    if resp.status == 401 || resp.status == 403 {
        // Cached CDN link may have expired early; clear cache so next attempt refreshes.
        let _ = host::kv_delete(&dl_cache_key(&entry_id, &dl.user_agent));
        return Err(err(ErrorCode::AuthRequired, t!("error.auth_expired")));
    }
    Err(err(
        ErrorCode::Network,
        t!(
            "error.api_failed",
            detail = format!("CDN read_bytes HTTP {}", resp.status)
        ),
    ))
}

pub fn mkdir(parent_id: String, name: String) -> Result<Entry, ExtensionError> {
    validate_name(&name)?;
    let cfg = Drive115Config::load()?;
    validate_write_allowed(&cfg)?;

    let res = if cfg.auth_mode_enum().is_open() {
        open::mkdir(&cfg, &parent_id, &name)
    } else {
        cookie::mkdir(&cfg, &parent_id, &name)
    };
    match res {
        Ok(meta) => Ok(meta.to_wit_entry()),
        Err(e) if e.code == ErrorCode::AlreadyExists => {
            // Idempotent mkdir: locate existing directory with matching name under `parent_id`.
            let mut offset = 0usize;
            loop {
                let (items, next_offset) = list_dir_page_raw(&cfg, &parent_id, offset)?;
                if let Some(existing) = items.into_iter().find(|i| i.is_dir && i.name == name) {
                    return Ok(existing.to_wit_entry());
                }
                match next_offset {
                    Some(next) if next > offset => offset = next,
                    _ => break,
                }
            }
            Err(e)
        }
        Err(e) => Err(e),
    }
}

pub fn move_entry(
    entry_id: String,
    dest_parent_id: String,
    new_name: String,
    _operation_id: String,
) -> Result<Entry, ExtensionError> {
    validate_name(&new_name)?;
    if entry_id == ROOT_ID {
        return Err(err_invalid("cannot move root directory"));
    }
    let cfg = Drive115Config::load()?;
    validate_write_allowed(&cfg)?;

    let current = stat_meta(&cfg, &entry_id)?
        .ok_or_else(|| err_not_found(t!("error.not_found", target = entry_id)))?;
    let need_move = current.parent_id.as_deref() != Some(dest_parent_id.as_str());
    let need_rename = current.name != new_name;

    if cfg.auth_mode_enum().is_open() {
        if need_move {
            open::move_only(&cfg, &entry_id, &dest_parent_id)?;
        }
        if need_rename {
            open::rename_only(&cfg, &entry_id, &new_name)?;
        }
    } else {
        if need_move {
            cookie::move_only(&cfg, &entry_id, &dest_parent_id)?;
        }
        if need_rename {
            cookie::rename_only(&cfg, &entry_id, &new_name)?;
        }
    }

    let updated = CachedEntryMeta {
        id: entry_id,
        parent_id: Some(dest_parent_id),
        name: new_name,
        is_dir: current.is_dir,
        size: current.size,
        modified_at: Some(host::now_ms() / 1000),
        pickcode: current.pickcode,
        sha1: current.sha1,
    };
    Ok(updated.to_wit_entry())
}

const BATCH_WRITE_CHUNK: usize = 100;

pub fn batch_move(
    entry_ids: Vec<String>,
    dest_parent_id: String,
    _operation_id: String,
) -> Result<Vec<BatchItemResult>, ExtensionError> {
    if entry_ids.is_empty() {
        return Ok(Vec::new());
    }
    let cfg = Drive115Config::load()?;
    validate_write_allowed(&cfg)?;

    let mut results: Vec<BatchItemResult> = Vec::with_capacity(entry_ids.len());
    let mut valid_ids: Vec<String> = Vec::with_capacity(entry_ids.len());
    for id in entry_ids {
        if id == ROOT_ID || id.trim().is_empty() {
            results.push(BatchItemResult {
                entry_id: id,
                ok: false,
                error: Some("cannot move root or empty entry id".to_owned()),
            });
        } else {
            valid_ids.push(id);
        }
    }

    let is_open = cfg.auth_mode_enum().is_open();
    for chunk in valid_ids.chunks(BATCH_WRITE_CHUNK) {
        let res = if is_open {
            open::batch_move(&cfg, chunk, &dest_parent_id)
        } else {
            cookie::batch_move(&cfg, chunk, &dest_parent_id)
        };
        match res {
            Ok(()) => {
                for id in chunk {
                    results.push(BatchItemResult {
                        entry_id: id.clone(),
                        ok: true,
                        error: None,
                    });
                }
            }
            Err(e) if matches!(e.code, ErrorCode::AuthRequired | ErrorCode::RateLimited) => {
                return Err(e);
            }
            Err(e) => {
                for id in chunk {
                    results.push(BatchItemResult {
                        entry_id: id.clone(),
                        ok: false,
                        error: Some(e.message.clone()),
                    });
                }
            }
        }
    }
    Ok(results)
}

pub fn batch_rename(
    items: Vec<BatchRenameItem>,
    _operation_id: String,
) -> Result<Vec<BatchItemResult>, ExtensionError> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let cfg = Drive115Config::load()?;
    validate_write_allowed(&cfg)?;
    if cfg.auth_mode_enum().is_open() {
        return Err(err(
            ErrorCode::Unsupported,
            "115 OpenAPI does not support batch rename with distinct names",
        ));
    }

    let mut results: Vec<BatchItemResult> = Vec::with_capacity(items.len());
    let mut valid_pairs: Vec<(String, String)> = Vec::with_capacity(items.len());
    for item in items {
        if item.entry_id == ROOT_ID || item.entry_id.trim().is_empty() {
            results.push(BatchItemResult {
                entry_id: item.entry_id,
                ok: false,
                error: Some("cannot rename root or empty entry id".to_owned()),
            });
            continue;
        }
        if let Err(e) = validate_name(&item.new_name) {
            results.push(BatchItemResult {
                entry_id: item.entry_id,
                ok: false,
                error: Some(e.message),
            });
            continue;
        }
        valid_pairs.push((item.entry_id, item.new_name));
    }

    for chunk in valid_pairs.chunks(BATCH_WRITE_CHUNK) {
        match cookie::batch_rename(&cfg, chunk) {
            Ok(chunk_res) => {
                for (entry_id, ok, error) in chunk_res {
                    results.push(BatchItemResult {
                        entry_id,
                        ok,
                        error,
                    });
                }
            }
            Err(e) if matches!(e.code, ErrorCode::AuthRequired | ErrorCode::RateLimited) => {
                return Err(e);
            }
            Err(e) => {
                for (entry_id, _) in chunk {
                    results.push(BatchItemResult {
                        entry_id: entry_id.clone(),
                        ok: false,
                        error: Some(e.message.clone()),
                    });
                }
            }
        }
    }
    Ok(results)
}

pub fn remove_entry(entry_id: String, _operation_id: String) -> Result<(), ExtensionError> {
    if entry_id == ROOT_ID {
        return Err(err_invalid("cannot remove root directory"));
    }
    let cfg = Drive115Config::load()?;
    validate_write_allowed(&cfg)?;

    if cfg.auth_mode_enum().is_open() {
        open::remove_entry(&cfg, &entry_id)?;
    } else {
        cookie::remove_entry(&cfg, &entry_id)?;
    }

    let _ = host::kv_delete(&dl_cache_key(&entry_id, cfg.effective_user_agent()));
    Ok(())
}

pub fn list_changes(cursor: Option<String>) -> Result<ChangeBatch, ExtensionError> {
    let cfg = Drive115Config::load()?;
    let now_sec = host::now_ms() / 1000;
    let use_life = cfg.watch_mode_enum() == WatchMode::Life && !cfg.auth_mode_enum().is_open();

    let Some(raw_cursor) = cursor.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        // On initial mount sync (no cursor yet), tell Cue to walk the mounted subtree
        // and persist our watermark cursor for subsequent incremental checks.
        let watermark = if use_life {
            format!("life:{now_sec}")
        } else {
            format!("manual:{now_sec}")
        };
        return Ok(ChangeBatch {
            items: vec![ChangeItem {
                event: ChangeEvent::RescanRequired("initial_sync".to_owned()),
                operation_id: None,
            }],
            next_cursor: watermark,
            has_more: false,
        });
    };

    if !use_life {
        return Ok(ChangeBatch {
            items: Vec::new(),
            next_cursor: format!("manual:{now_sec}"),
            has_more: false,
        });
    }

    let Some((begin_sec, offset)) = parse_life_cursor_with_offset(raw_cursor) else {
        return Ok(ChangeBatch {
            items: vec![ChangeItem {
                event: ChangeEvent::RescanRequired("cursor_reset".to_owned()),
                operation_id: None,
            }],
            next_cursor: format!("life:{now_sec}"),
            has_more: false,
        });
    };

    if now_sec.saturating_sub(begin_sec) > LIFE_RESCAN_MAX_AGE_SEC {
        return Ok(ChangeBatch {
            items: vec![ChangeItem {
                event: ChangeEvent::RescanRequired("cursor_expired".to_owned()),
                operation_id: None,
            }],
            next_cursor: format!("life:{now_sec}"),
            has_more: false,
        });
    }

    if now_sec <= begin_sec && offset == 0 {
        return Ok(ChangeBatch {
            items: Vec::new(),
            next_cursor: format!("life:{begin_sec}"),
            has_more: false,
        });
    }

    // Apply a 60s overlap lookback window on page 0 to catch server-side event lag.
    // Events are returned statelessly per caller cursor so multiple projections sharing this
    // `drive115` instance never swallow each other's events.
    let query_begin = if offset == 0 {
        begin_sec.saturating_sub(LIFE_OVERLAP_SEC)
    } else {
        begin_sec
    };

    match cookie::fetch_life_events(&cfg, query_begin, now_sec, offset) {
        Ok((records, max_ts, has_more)) => {
            let mut items = Vec::with_capacity(records.len());
            let mut metas_to_cache = Vec::new();

            for rec in records {
                match rec.event {
                    cookie::LifeEvent::Upserted(meta) => {
                        let wit = meta.to_wit_entry();
                        metas_to_cache.push(meta);
                        items.push(ChangeItem {
                            event: ChangeEvent::Upserted(wit),
                            operation_id: None,
                        });
                    }
                    cookie::LifeEvent::Removed(id) => {
                        items.push(ChangeItem {
                            event: ChangeEvent::Removed(id),
                            operation_id: None,
                        });
                    }
                }
            }

            cache_pickcodes(&metas_to_cache);
            let next_cursor = if has_more {
                format!("life:{query_begin}:{}", offset.saturating_add(LIFE_PAGE_SIZE))
            } else {
                let next_ts = max_ts.max(now_sec);
                format!("life:{next_ts}")
            };
            Ok(ChangeBatch {
                items,
                next_cursor,
                has_more,
            })
        }
        Err(e) if e.code == ErrorCode::AuthRequired || e.code == ErrorCode::RateLimited => Err(e),
        Err(e) => {
            // Safe degradation: never emit destructive removals on transient life API errors.
            log_warn(format!("115 life events fetch failed: {}", e.message));
            let keep_cursor = if offset > 0 {
                format!("life:{begin_sec}:{offset}")
            } else {
                format!("life:{begin_sec}")
            };
            Ok(ChangeBatch {
                items: Vec::new(),
                next_cursor: keep_cursor,
                has_more: false,
            })
        }
    }
}

pub fn resolve_playback(req: PlaybackRequest) -> Result<PlaybackTarget, ExtensionError> {
    if req.entry_id == ROOT_ID {
        return Err(err_invalid("cannot play root directory"));
    }
    let cfg = Drive115Config::load()?;
    let mode = cfg.playback_mode_enum();
    let ua_override = match mode {
        PlaybackMode::Redirect => req.user_agent.as_deref(),
        PlaybackMode::Proxy => None,
    };

    let dl = resolve_download(&cfg, &req.entry_id, ua_override)?;
    match mode {
        PlaybackMode::Redirect => Ok(PlaybackTarget::Redirect(RedirectTarget {
            url: dl.url,
            expires_at: Some(dl.expires_at_ms),
        })),
        PlaybackMode::Proxy => {
            let mut headers = vec![
                Header {
                    name: "user-agent".to_owned(),
                    value: dl.user_agent,
                },
                Header {
                    name: "referer".to_owned(),
                    value: "https://115.com/".to_owned(),
                },
            ];
            if let Some(cookie) = dl.cookie_header.filter(|s| !s.is_empty()) {
                headers.push(Header {
                    name: "cookie".to_owned(),
                    value: cookie,
                });
            }
            Ok(PlaybackTarget::Proxy(ProxyTarget {
                url: dl.url,
                headers,
                expires_at: Some(dl.expires_at_ms),
            }))
        }
    }
}

pub fn parse_life_cursor_with_offset(raw: &str) -> Option<(i64, usize)> {
    let rest = raw.strip_prefix("life:")?;
    if let Some((ts_str, off_str)) = rest.split_once(':') {
        let ts = ts_str.parse::<i64>().ok()?;
        let off = off_str.parse::<usize>().ok()?;
        Some((ts, off))
    } else {
        Some((rest.parse::<i64>().ok()?, 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_life_cursor_and_rejects_other_prefixes() {
        assert_eq!(
            parse_life_cursor_with_offset("life:1720000000"),
            Some((1_720_000_000, 0))
        );
        assert_eq!(
            parse_life_cursor_with_offset("life:1720000000:200"),
            Some((1_720_000_000, 200))
        );
        assert_eq!(parse_life_cursor_with_offset("manual:1720000000"), None);
        assert_eq!(parse_life_cursor_with_offset("invalid"), None);
    }

    #[test]
    fn parses_two_phase_and_legacy_flat_cursors() {
        assert_eq!(parse_flat_cursor(None), FlatCursor::Initial);
        assert_eq!(parse_flat_cursor(Some("dirs:2")), FlatCursor::CookieDirsPage(2));
        assert_eq!(parse_flat_cursor(Some("odirs:1150")), FlatCursor::OpenDirsPage(1150));
        assert_eq!(
            parse_flat_cursor(Some("files:off:0")),
            FlatCursor::FilesPage {
                offset: 0,
                prev_count: None,
            }
        );
        assert_eq!(
            parse_flat_cursor(Some("files:off:2300:cnt:5400")),
            FlatCursor::FilesPage {
                offset: 2300,
                prev_count: Some(5400),
            }
        );
        // Legacy format remains backward-compatible for in-flight checkpoints.
        assert_eq!(
            parse_flat_cursor(Some("off:1150")),
            FlatCursor::FilesPage {
                offset: 1150,
                prev_count: None,
            }
        );
        assert_eq!(
            parse_flat_cursor(Some("off:2300:cnt:5400")),
            FlatCursor::FilesPage {
                offset: 2300,
                prev_count: Some(5400),
            }
        );
    }

    #[test]
    fn pickcode_shards_are_in_bounds() {
        for id in ["0", "123456", "2938475612987654", "abc"] {
            assert!(pickcode_shard_index(id) < PICKCODE_SHARDS);
            assert!(dir_pickcode_shard_index(id) < DIR_PICKCODE_SHARDS);
        }
    }
}
