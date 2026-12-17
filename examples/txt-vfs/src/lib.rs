mod dsl;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::Path,
};

use cue_extension_sdk::{
    BatchItemResult, BatchRenameItem, ChangeBatch, ChangeEvent, ChangeItem, Entry, EntryKind,
    ExtensionGuest, HttpRouteGuest, ListPage, PlaybackRequest, PlaybackTarget, ProxyTarget,
    RedirectTarget, RouteRequest, RouteResponse, StorageGuest, export_extension,
    prelude::{
        ErrorCode, ExtensionError, Header, config_or_default, err, err_exists, err_internal, err_invalid,
        err_not_found, host, kv_get_json, kv_set_json, log_info, log_warn,
    },
};
use serde::{Deserialize, Serialize};

use dsl::{Node, NodeKind, format_tree, parse_tree};

const ROOT_ID: &str = "root";
const KV_STATE_KEY: &str = "vfs.state.v1";
const KV_OP_PREFIX: &str = "vfs.op.";
const DEFAULT_VIDEO_SIZE: u64 = 1024 * 1024 * 1024;
const DEMO_MP4_BYTES: &[u8] = b"CUE-TXT-VFS-DEMO-MEDIA-STREAM-0123456789ABCDEF";
const SIGN_SECRET: &str = "cue-txt-vfs-demo-hmac-key";

const STARTER_TREE_TXT: &str = r#"# Cue 文本虚拟文件系统示例（花括号表示目录，保存后即同步变更）
# 搭配「本地规则刮削器」可直接测试整理与 STRM 投影：
待整理 {
    "流浪地球2.mp4"
    "庆余年S1E2.mkv"
}
movies {
}
tv {
}
"#;

#[derive(Debug, Deserialize)]
struct TxtVfsConfig {
    /// Path inside the plugin's sandbox data directory (e.g. `~/tree.txt` -> `/data/tree.txt`)
    /// or an explicit preopened guest path (e.g. `/vfs/tree.txt`).
    #[serde(default = "default_file_path")]
    file: String,
    /// Plugin-controlled watch mode (`"poll"` | `"off"`).
    #[serde(default = "default_watch_mode")]
    watch_mode: String,
    /// Polling interval in seconds when `watch_mode == "poll"`.
    #[serde(default = "default_poll_interval")]
    poll_interval_sec: u64,
    /// Playback delivery strategy (`"redirect"` | `"proxy"`).
    #[serde(default = "default_playback_mode")]
    playback_mode: String,
    /// Optional default upstream URL when a file has no explicit `-> url`.
    #[serde(default)]
    default_media_url: String,
    /// Demonstrate multi-hop 302 auth redirect via `/ext/route/{instance}/hop1 -> hop2 -> target`.
    #[serde(default = "default_true")]
    multi_hop_redirect: bool,
    /// Page size for `list_subtree_flat` (`0` disables flat listing to test BFS fallback).
    #[serde(default = "default_flat_page_size")]
    flat_page_size: usize,
}

fn default_file_path() -> String {
    "~/tree.txt".to_owned()
}

fn default_watch_mode() -> String {
    "poll".to_owned()
}

fn default_poll_interval() -> u64 {
    5
}

fn default_playback_mode() -> String {
    "redirect".to_owned()
}

fn default_true() -> bool {
    true
}

fn default_flat_page_size() -> usize {
    200
}

impl Default for TxtVfsConfig {
    fn default() -> Self {
        Self {
            file: default_file_path(),
            watch_mode: default_watch_mode(),
            poll_interval_sec: default_poll_interval(),
            playback_mode: default_playback_mode(),
            default_media_url: String::new(),
            multi_hop_redirect: true,
            flat_page_size: default_flat_page_size(),
        }
    }
}

fn load_and_validate_config() -> Result<TxtVfsConfig, ExtensionError> {
    let raw = host::get_config();
    let cfg: TxtVfsConfig = if raw.trim().is_empty() {
        TxtVfsConfig::default()
    } else {
        serde_json::from_str(&raw).map_err(|e| err_invalid(format!("配置 JSON 格式错误: {e}")))?
    };
    let _ = resolve_guest_path(&cfg.file)?;
    Ok(cfg)
}

fn sanitize_instance_slug(raw: &str) -> String {
    let slug: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = slug.trim_matches('.');
    if trimmed.is_empty() {
        "default".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn resolve_guest_path(raw: &str) -> Result<String, ExtensionError> {
    let instance_id = host::get_instance_id();
    let safe_id = sanitize_instance_slug(&instance_id);
    let mut normalized = raw.trim().replace('\\', "/");
    if normalized.contains("{instance_id}") {
        normalized = normalized.replace("{instance_id}", &safe_id);
    } else if normalized == "~/tree.txt"
        && !instance_id.is_empty()
        && instance_id != "cue.example.txt-vfs"
    {
        // Multi-instance default isolation: non-singleton instances automatically get their own file.
        normalized = format!("~/tree-{safe_id}.txt");
    }
    if normalized.is_empty() {
        return Err(err_invalid("虚拟目录树文件路径不能为空，例如 ~/tree.txt"));
    }
    if normalized.split('/').any(|seg| seg == "..") {
        return Err(err_invalid("路径不允许包含 '..' 越权访问外部目录"));
    }
    if normalized == "~" || normalized == "~/" {
        return Err(err_invalid("请指定具体文件名，例如 ~/tree.txt"));
    }
    if let Some(rest) = normalized.strip_prefix("~/") {
        let cleaned = rest.trim_start_matches('/');
        if cleaned.is_empty() {
            return Err(err_invalid("请指定具体文件名，例如 ~/tree.txt"));
        }
        return Ok(format!("/data/{cleaned}"));
    }
    if normalized.starts_with('/') {
        return Ok(normalized);
    }
    let cleaned = normalized.trim_start_matches("./");
    if cleaned.is_empty() {
        return Err(err_invalid("请指定具体文件名，例如 ~/tree.txt"));
    }
    Ok(format!("/data/{cleaned}"))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredEntry {
    id: String,
    parent_id: Option<String>,
    name: String,
    rel_path: String,
    is_dir: bool,
    size: u64,
    revision: String,
    target_url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedState {
    next_id: u64,
    cursor_seq: u64,
    /// Map of `rel_path` -> `entry_id` so unchanged paths keep stable IDs across edits.
    path_to_id: BTreeMap<String, String>,
    /// Live snapshot synced with disk, keyed by `entry_id`.
    entries: BTreeMap<String, StoredEntry>,
    /// Snapshot as of the last `list_changes` cursor so mutations via `mkdir`/`move`/`stat` never mask deltas.
    #[serde(default)]
    reported_entries: BTreeMap<String, StoredEntry>,
    /// Recent operations (`entry_id` -> `operation_id`) so list_changes can tag self-triggered moves.
    pending_op_tags: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedOp {
    entry: Option<StoredEntry>,
}

struct TxtVfs;

impl ExtensionGuest for TxtVfs {
    fn health() -> Result<String, ExtensionError> {
        let cfg = load_and_validate_config()?;
        let guest_path = resolve_guest_path(&cfg.file)?;
        let text = read_txt(&guest_path)?;
        let nodes = parse_tree(&text).map_err(err_invalid)?;
        let watch_desc = if cfg.watch_mode.eq_ignore_ascii_case("off") {
            "关闭".to_owned()
        } else {
            format!("轮询 {}s", cfg.poll_interval_sec.clamp(1, 3600))
        };
        let play_desc = if cfg.playback_mode.eq_ignore_ascii_case("proxy") {
            "服务端代理"
        } else {
            "302 重定向"
        };
        Ok(format!(
            "ok ({}，{} 个顶级条目，监听：{}，播放：{})",
            cfg.file,
            nodes.len(),
            watch_desc,
            play_desc
        ))
    }
}

impl StorageGuest for TxtVfs {
    fn root() -> Result<Entry, ExtensionError> {
        Ok(root_entry())
    }

    fn resolve_path(path: String) -> Result<Entry, ExtensionError> {
        let normalized = path.trim().replace('\\', "/");
        if normalized.is_empty() || normalized == "/" || normalized == "~" || normalized == "~/" {
            return Ok(root_entry());
        }
        let cfg: TxtVfsConfig = config_or_default();
        let (state, _) = sync_from_disk(&cfg)?;
        let stripped = normalized
            .strip_prefix("~/")
            .unwrap_or(&normalized)
            .trim_matches('/');
        if stripped.is_empty() {
            return Ok(root_entry());
        }
        if let Some(entry) = state.entries.values().find(|e| e.rel_path == stripped) {
            return Ok(to_wit_entry(entry));
        }
        if let Some(entry) = state.entries.get(normalized.trim()) {
            return Ok(to_wit_entry(entry));
        }
        Err(err_not_found(format!("路径不存在: {path}")))
    }

    fn stat(entry_id: String) -> Result<Option<Entry>, ExtensionError> {
        if entry_id == ROOT_ID {
            return Ok(Some(root_entry()));
        }
        let cfg: TxtVfsConfig = config_or_default();
        let (state, _) = sync_from_disk(&cfg)?;
        Ok(state.entries.get(&entry_id).map(to_wit_entry))
    }

    fn list_dir(parent_id: String, _cursor: Option<String>) -> Result<ListPage, ExtensionError> {
        let cfg: TxtVfsConfig = config_or_default();
        let (state, _) = sync_from_disk(&cfg)?;
        if parent_id != ROOT_ID && !state.entries.get(&parent_id).is_some_and(|e| e.is_dir) {
            return Err(err_not_found(format!("directory not found: {parent_id}")));
        }
        let mut entries: Vec<Entry> = state
            .entries
            .values()
            .filter(|e| e.parent_id.as_deref() == Some(parent_id.as_str()))
            .map(to_wit_entry)
            .collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(ListPage {
            entries,
            next_cursor: None,
        })
    }

    fn list_subtree_flat(
        root_id: String,
        cursor: Option<String>,
    ) -> Result<ListPage, ExtensionError> {
        let cfg: TxtVfsConfig = config_or_default();
        if cfg.flat_page_size == 0 {
            return Err(err(ErrorCode::Unsupported, "flat listing disabled"));
        }
        let (state, _) = sync_from_disk(&cfg)?;
        let root_prefix = if root_id == ROOT_ID {
            String::new()
        } else {
            let Some(dir) = state.entries.get(&root_id).filter(|e| e.is_dir) else {
                return Err(err_not_found(format!("directory not found: {root_id}")));
            };
            format!("{}/", dir.rel_path)
        };

        let mut files: Vec<&StoredEntry> = state
            .entries
            .values()
            .filter(|e| {
                !e.is_dir
                    && (root_prefix.is_empty() || e.rel_path.starts_with(&root_prefix))
            })
            .collect();
        files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

        let offset = cursor
            .as_deref()
            .and_then(|c| c.strip_prefix("off:"))
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        let page_size = cfg.flat_page_size.max(1);
        let slice_start = offset.min(files.len());
        let slice_end = slice_start.saturating_add(page_size).min(files.len());
        let entries: Vec<Entry> = files[slice_start..slice_end]
            .iter()
            .map(|e| to_wit_entry(e))
            .collect();
        let next_cursor = (slice_end < files.len()).then(|| format!("off:{slice_end}"));
        Ok(ListPage {
            entries,
            next_cursor,
        })
    }

    fn resolve_ancestors(entry_id: String) -> Result<Vec<Entry>, ExtensionError> {
        if entry_id == ROOT_ID || entry_id.trim().is_empty() {
            return Ok(Vec::new());
        }
        let cfg: TxtVfsConfig = config_or_default();
        let (state, _) = sync_from_disk(&cfg)?;
        let mut chain = Vec::new();
        let mut cur_id = entry_id;
        for _ in 0..64 {
            if cur_id == ROOT_ID {
                break;
            }
            let Some(entry) = state.entries.get(&cur_id) else {
                break;
            };
            chain.push(to_wit_entry(entry));
            match &entry.parent_id {
                Some(pid) if pid != ROOT_ID && pid != &cur_id => cur_id = pid.clone(),
                _ => break,
            }
        }
        chain.reverse();
        Ok(chain)
    }

    fn read_bytes(entry_id: String, offset: u64, limit: u32) -> Result<Vec<u8>, ExtensionError> {
        let cfg: TxtVfsConfig = config_or_default();
        let (state, _) = sync_from_disk(&cfg)?;
        let entry = state
            .entries
            .get(&entry_id)
            .ok_or_else(|| err_not_found(format!("entry not found: {entry_id}")))?;
        if entry.is_dir {
            return Err(err_invalid("cannot read bytes of a directory"));
        }
        let content = synthesize_companion_bytes(&entry.name);
        let start = (offset as usize).min(content.len());
        let end = start.saturating_add(limit as usize).min(content.len());
        Ok(content[start..end].to_vec())
    }

    fn mkdir(parent_id: String, name: String) -> Result<Entry, ExtensionError> {
        validate_name(&name)?;
        let cfg: TxtVfsConfig = config_or_default();
        let guest_path = resolve_guest_path(&cfg.file)?;
        let (mut state, mut nodes) = sync_from_disk(&cfg)?;

        let parent_path = resolve_dir_path(&state, &parent_id)?;
        let target_rel = join_rel(&parent_path, &name);

        // Idempotent if the directory already exists.
        if let Some(existing) = state
            .entries
            .values()
            .find(|e| e.rel_path == target_rel && e.is_dir)
        {
            return Ok(to_wit_entry(existing));
        }
        if state.entries.values().any(|e| e.rel_path == target_rel) {
            return Err(err_exists(format!(
                "file already exists at directory path: {target_rel}"
            )));
        }

        insert_node_at(&mut nodes, &parent_path, Node::dir(name.clone(), Vec::new()))?;
        write_txt(&guest_path, &format_tree(&nodes))?;

        let (updated, _) = rebuild_state(&mut state, &nodes, None);
        save_state(&state)?;
        let created = updated
            .into_iter()
            .find(|e| e.rel_path == target_rel)
            .ok_or_else(|| err_internal("created directory missing after rebuild"))?;
        log_info(format!("mkdir: {target_rel} (id={})", created.id));
        Ok(to_wit_entry(&created))
    }

    fn move_entry(
        entry_id: String,
        dest_parent_id: String,
        new_name: String,
        operation_id: String,
    ) -> Result<Entry, ExtensionError> {
        validate_name(&new_name)?;
        if entry_id == ROOT_ID {
            return Err(err_invalid("cannot move root directory"));
        }

        // Idempotency check.
        let op_key = format!("{KV_OP_PREFIX}{operation_id}");
        if let Some(cached) = kv_get_json::<CachedOp>(&op_key)
            && let Some(entry) = cached.entry
        {
            return Ok(to_wit_entry(&entry));
        }

        let cfg: TxtVfsConfig = config_or_default();
        let guest_path = resolve_guest_path(&cfg.file)?;
        let (mut state, mut nodes) = sync_from_disk(&cfg)?;

        let src = state
            .entries
            .get(&entry_id)
            .cloned()
            .ok_or_else(|| err_not_found(format!("entry not found: {entry_id}")))?;
        let dest_parent_path = resolve_dir_path(&state, &dest_parent_id)?;
        let dest_rel = join_rel(&dest_parent_path, &new_name);

        if src.rel_path == dest_rel {
            return Ok(to_wit_entry(&src));
        }
        if state
            .entries
            .values()
            .any(|e| e.rel_path == dest_rel && e.id != entry_id)
        {
            return Err(err_exists(format!("destination already exists: {dest_rel}")));
        }

        let mut moved_node = take_node_at(&mut nodes, &src.rel_path)
            .ok_or_else(|| err_not_found(format!("source path missing in tree: {}", src.rel_path)))?;
        moved_node.name = new_name.clone();

        insert_node_at(&mut nodes, &dest_parent_path, moved_node)?;
        write_txt(&guest_path, &format_tree(&nodes))?;

        // Preserve stable `entry_id` across the move/rename!
        state.path_to_id.remove(&src.rel_path);
        state.path_to_id.insert(dest_rel.clone(), entry_id.clone());
        // If moving a directory, remap descendant paths to keep their IDs stable too.
        if src.is_dir {
            let prefix = format!("{}/", src.rel_path);
            let remaps: Vec<(String, String)> = state
                .path_to_id
                .iter()
                .filter(|(p, _)| p.starts_with(&prefix))
                .map(|(p, id)| (p.clone(), id.clone()))
                .collect();
            for (old_p, id) in remaps {
                state.path_to_id.remove(&old_p);
                let suffix = &old_p[prefix.len()..];
                state
                    .path_to_id
                    .insert(format!("{dest_rel}/{suffix}"), id);
            }
        }

        state
            .pending_op_tags
            .insert(entry_id.clone(), operation_id.clone());
        let _ = rebuild_state(&mut state, &nodes, Some((&entry_id, &operation_id)));
        save_state(&state)?;

        let moved = state
            .entries
            .get(&entry_id)
            .cloned()
            .ok_or_else(|| err_internal("moved entry missing after rebuild"))?;
        let _ = kv_set_json(&op_key, &CachedOp { entry: Some(moved.clone()) });
        log_info(format!(
            "move-entry: {} -> {} (id={}, op={})",
            src.rel_path, dest_rel, entry_id, operation_id
        ));
        Ok(to_wit_entry(&moved))
    }

    fn batch_move(
        entry_ids: Vec<String>,
        dest_parent_id: String,
        operation_id: String,
    ) -> Result<Vec<BatchItemResult>, ExtensionError> {
        if entry_ids.is_empty() {
            return Ok(Vec::new());
        }
        let cfg: TxtVfsConfig = config_or_default();
        let guest_path = resolve_guest_path(&cfg.file)?;
        let (mut state, mut nodes) = sync_from_disk(&cfg)?;
        let dest_parent_path = resolve_dir_path(&state, &dest_parent_id)?;

        let mut results = Vec::with_capacity(entry_ids.len());
        let mut modified = false;

        for entry_id in entry_ids {
            if entry_id == ROOT_ID {
                results.push(BatchItemResult {
                    entry_id,
                    ok: false,
                    error: Some("cannot move root directory".to_owned()),
                });
                continue;
            }
            let Some(src) = state.entries.get(&entry_id).cloned() else {
                results.push(BatchItemResult {
                    entry_id,
                    ok: false,
                    error: Some("entry not found".to_owned()),
                });
                continue;
            };
            let dest_rel = join_rel(&dest_parent_path, &src.name);
            if src.rel_path == dest_rel {
                results.push(BatchItemResult {
                    entry_id,
                    ok: true,
                    error: None,
                });
                continue;
            }
            if state
                .entries
                .values()
                .any(|e| e.rel_path == dest_rel && e.id != entry_id)
            {
                results.push(BatchItemResult {
                    entry_id,
                    ok: false,
                    error: Some(format!("destination already exists: {dest_rel}")),
                });
                continue;
            }
            let Some(moved_node) = take_node_at(&mut nodes, &src.rel_path) else {
                results.push(BatchItemResult {
                    entry_id,
                    ok: false,
                    error: Some(format!("source path missing in tree: {}", src.rel_path)),
                });
                continue;
            };
            if let Err(err) = insert_node_at(&mut nodes, &dest_parent_path, moved_node) {
                results.push(BatchItemResult {
                    entry_id,
                    ok: false,
                    error: Some(err.message),
                });
                continue;
            }

            state.path_to_id.remove(&src.rel_path);
            state.path_to_id.insert(dest_rel.clone(), entry_id.clone());
            if src.is_dir {
                let prefix = format!("{}/", src.rel_path);
                let remaps: Vec<(String, String)> = state
                    .path_to_id
                    .iter()
                    .filter(|(p, _)| p.starts_with(&prefix))
                    .map(|(p, id)| (p.clone(), id.clone()))
                    .collect();
                for (old_p, id) in remaps {
                    state.path_to_id.remove(&old_p);
                    let suffix = &old_p[prefix.len()..];
                    state
                        .path_to_id
                        .insert(format!("{dest_rel}/{suffix}"), id);
                }
            }
            state
                .pending_op_tags
                .insert(entry_id.clone(), operation_id.clone());
            let _ = rebuild_state(&mut state, &nodes, Some((&entry_id, &operation_id)));
            modified = true;
            results.push(BatchItemResult {
                entry_id,
                ok: true,
                error: None,
            });
        }

        if modified {
            write_txt(&guest_path, &format_tree(&nodes))?;
            save_state(&state)?;
            log_info(format!(
                "batch-move: {} items -> {} (op={})",
                results.len(),
                dest_parent_id,
                operation_id
            ));
        }

        Ok(results)
    }

    fn batch_rename(
        items: Vec<BatchRenameItem>,
        operation_id: String,
    ) -> Result<Vec<BatchItemResult>, ExtensionError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let cfg: TxtVfsConfig = config_or_default();
        let guest_path = resolve_guest_path(&cfg.file)?;
        let (mut state, mut nodes) = sync_from_disk(&cfg)?;

        let mut results = Vec::with_capacity(items.len());
        let mut modified = false;

        for item in items {
            let entry_id = item.entry_id;
            if let Err(err) = validate_name(&item.new_name) {
                results.push(BatchItemResult {
                    entry_id,
                    ok: false,
                    error: Some(err.message),
                });
                continue;
            }
            if entry_id == ROOT_ID {
                results.push(BatchItemResult {
                    entry_id,
                    ok: false,
                    error: Some("cannot rename root directory".to_owned()),
                });
                continue;
            }
            let Some(src) = state.entries.get(&entry_id).cloned() else {
                results.push(BatchItemResult {
                    entry_id,
                    ok: false,
                    error: Some("entry not found".to_owned()),
                });
                continue;
            };
            let parent_rel = src
                .rel_path
                .rsplit_once('/')
                .map(|(p, _)| p)
                .unwrap_or("");
            let dest_rel = join_rel(parent_rel, &item.new_name);
            if src.rel_path == dest_rel {
                results.push(BatchItemResult {
                    entry_id,
                    ok: true,
                    error: None,
                });
                continue;
            }
            if state
                .entries
                .values()
                .any(|e| e.rel_path == dest_rel && e.id != entry_id)
            {
                results.push(BatchItemResult {
                    entry_id,
                    ok: false,
                    error: Some(format!("destination already exists: {dest_rel}")),
                });
                continue;
            }
            let Some(mut moved_node) = take_node_at(&mut nodes, &src.rel_path) else {
                results.push(BatchItemResult {
                    entry_id,
                    ok: false,
                    error: Some(format!("source path missing in tree: {}", src.rel_path)),
                });
                continue;
            };
            moved_node.name = item.new_name.clone();
            if let Err(err) = insert_node_at(&mut nodes, parent_rel, moved_node) {
                results.push(BatchItemResult {
                    entry_id,
                    ok: false,
                    error: Some(err.message),
                });
                continue;
            }

            state.path_to_id.remove(&src.rel_path);
            state.path_to_id.insert(dest_rel.clone(), entry_id.clone());
            if src.is_dir {
                let prefix = format!("{}/", src.rel_path);
                let remaps: Vec<(String, String)> = state
                    .path_to_id
                    .iter()
                    .filter(|(p, _)| p.starts_with(&prefix))
                    .map(|(p, id)| (p.clone(), id.clone()))
                    .collect();
                for (old_p, id) in remaps {
                    state.path_to_id.remove(&old_p);
                    let suffix = &old_p[prefix.len()..];
                    state
                        .path_to_id
                        .insert(format!("{dest_rel}/{suffix}"), id);
                }
            }
            state
                .pending_op_tags
                .insert(entry_id.clone(), operation_id.clone());
            let _ = rebuild_state(&mut state, &nodes, Some((&entry_id, &operation_id)));
            modified = true;
            results.push(BatchItemResult {
                entry_id,
                ok: true,
                error: None,
            });
        }

        if modified {
            write_txt(&guest_path, &format_tree(&nodes))?;
            save_state(&state)?;
            log_info(format!(
                "batch-rename: {} items (op={})",
                results.len(),
                operation_id
            ));
        }

        Ok(results)
    }

    fn remove_entry(entry_id: String, operation_id: String) -> Result<(), ExtensionError> {
        if entry_id == ROOT_ID {
            return Err(err_invalid("cannot remove root directory"));
        }
        let op_key = format!("{KV_OP_PREFIX}{operation_id}");
        if kv_get_json::<CachedOp>(&op_key).is_some() {
            return Ok(());
        }

        let cfg: TxtVfsConfig = config_or_default();
        let guest_path = resolve_guest_path(&cfg.file)?;
        let (mut state, mut nodes) = sync_from_disk(&cfg)?;
        let Some(src) = state.entries.get(&entry_id).cloned() else {
            let _ = kv_set_json(&op_key, &CachedOp { entry: None });
            return Ok(());
        };

        let _ = take_node_at(&mut nodes, &src.rel_path);
        write_txt(&guest_path, &format_tree(&nodes))?;
        state.path_to_id.remove(&src.rel_path);
        let _ = rebuild_state(&mut state, &nodes, None);
        save_state(&state)?;
        let _ = kv_set_json(&op_key, &CachedOp { entry: None });
        log_info(format!(
            "remove-entry: {} (id={}, op={})",
            src.rel_path, entry_id, operation_id
        ));
        Ok(())
    }

    fn list_changes(cursor: Option<String>) -> Result<ChangeBatch, ExtensionError> {
        let cfg: TxtVfsConfig = config_or_default();
        let guest_path = resolve_guest_path(&cfg.file)?;
        let text = read_txt(&guest_path)?;
        let nodes = match parse_tree(&text) {
            Ok(n) => n,
            Err(parse_err) => {
                // Critical safety rule: syntax error while user edits .txt must NEVER
                // look like an empty directory.
                log_warn(format!("syntax error in {}: {parse_err}", cfg.file));
                return Err(err(
                    ErrorCode::InvalidArg,
                    format!("failed to parse {}: {parse_err}", cfg.file),
                ));
            }
        };

        let mut state: PersistedState = kv_get_json(KV_STATE_KEY).unwrap_or_default();
        let prev_entries = state.reported_entries.clone();
        let op_tags = std::mem::take(&mut state.pending_op_tags);
        let (current_list, _) = rebuild_state(&mut state, &nodes, None);

        let is_initial = cursor.is_none();
        let mut items: Vec<ChangeItem> = Vec::new();

        if is_initial {
            for entry in &current_list {
                items.push(ChangeItem {
                    event: ChangeEvent::Upserted(to_wit_entry(entry)),
                    operation_id: None,
                });
            }
        } else {
            let mut seen: HashSet<String> = HashSet::new();
            for entry in &current_list {
                seen.insert(entry.id.clone());
                let changed = match prev_entries.get(&entry.id) {
                    None => true,
                    Some(old) => {
                        old.rel_path != entry.rel_path
                            || old.name != entry.name
                            || old.parent_id != entry.parent_id
                            || old.is_dir != entry.is_dir
                            || old.size != entry.size
                            || old.revision != entry.revision
                    }
                };
                if changed {
                    items.push(ChangeItem {
                        event: ChangeEvent::Upserted(to_wit_entry(entry)),
                        operation_id: op_tags.get(&entry.id).cloned(),
                    });
                }
            }
            for old_id in prev_entries.keys() {
                if !seen.contains(old_id) {
                    items.push(ChangeItem {
                        event: ChangeEvent::Removed(old_id.clone()),
                        operation_id: None,
                    });
                }
            }
        }

        state.reported_entries = state.entries.clone();
        state.cursor_seq += 1;
        let next_cursor = format!("seq:{}", state.cursor_seq);
        save_state(&state)?;

        Ok(ChangeBatch {
            items,
            next_cursor,
            has_more: false,
        })
    }

    fn resolve_playback(req: PlaybackRequest) -> Result<PlaybackTarget, ExtensionError> {
        let cfg: TxtVfsConfig = config_or_default();
        let (state, _) = sync_from_disk(&cfg)?;
        let entry = state
            .entries
            .get(&req.entry_id)
            .ok_or_else(|| err_not_found(format!("entry not found: {}", req.entry_id)))?;
        if entry.is_dir {
            return Err(err_invalid("cannot play a directory"));
        }

        let upstream_url = entry
            .target_url
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                (!cfg.default_media_url.is_empty()).then_some(cfg.default_media_url.as_str())
            });

        if cfg.playback_mode.eq_ignore_ascii_case("proxy") {
            if let Some(url) = upstream_url {
                return Ok(PlaybackTarget::Proxy(ProxyTarget {
                    url: url.to_owned(),
                    headers: vec![Header {
                        name: "x-cue-plugin".to_owned(),
                        value: "cue.example.txt-vfs".to_owned(),
                    }],
                    expires_at: Some(host::now_ms() + 300_000),
                }));
            }
            return Ok(PlaybackTarget::ExtensionRoute(format!(
                "media?id={}",
                url_encode(&entry.id)
            )));
        }

        if cfg.multi_hop_redirect {
            // Hop 1: redirect player into our plugin HTTP route to obtain fresh signed hop.
            return Ok(PlaybackTarget::ExtensionRoute(format!(
                "hop1?id={}",
                url_encode(&entry.id)
            )));
        }

        if let Some(url) = upstream_url {
            return Ok(PlaybackTarget::Redirect(RedirectTarget {
                url: url.to_owned(),
                expires_at: Some(host::now_ms() + 300_000),
            }));
        }

        Ok(PlaybackTarget::ExtensionRoute(format!(
            "media?id={}",
            url_encode(&entry.id)
        )))
    }
}

impl HttpRouteGuest for TxtVfs {
    fn handle(req: RouteRequest) -> Result<RouteResponse, ExtensionError> {
        let cfg: TxtVfsConfig = config_or_default();
        let query: HashMap<&str, &str> = req
            .query
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let token_suffix = query
            .get("token")
            .map(|t| format!("&token={}", url_encode(t)))
            .unwrap_or_default();

        match req.path.trim_start_matches('/') {
            "hop1" => {
                let id = query
                    .get("id")
                    .copied()
                    .ok_or_else(|| err_invalid("missing id"))?;
                let (state, _) = sync_from_disk(&cfg)?;
                if !state.entries.contains_key(id) {
                    return Ok(text_response(404, "entry not found"));
                }
                let exp = host::now_ms() + 60_000;
                let sig = sign_token(id, exp);
                let loc = format!("hop2?id={}&exp={exp}&sig={sig}{token_suffix}", url_encode(id));
                Ok(redirect_response(loc, "txt-vfs-hop1"))
            }
            "hop2" => {
                let id = query
                    .get("id")
                    .copied()
                    .ok_or_else(|| err_invalid("missing id"))?;
                let exp: i64 = query
                    .get("exp")
                    .and_then(|v| v.parse().ok())
                    .ok_or_else(|| err_invalid("missing exp"))?;
                let sig = query
                    .get("sig")
                    .copied()
                    .ok_or_else(|| err_invalid("missing sig"))?;
                if exp < host::now_ms() || sig != sign_token(id, exp) {
                    return Ok(text_response(403, "expired or invalid hop signature"));
                }
                let (state, _) = sync_from_disk(&cfg)?;
                let Some(entry) = state.entries.get(id) else {
                    return Ok(text_response(404, "entry not found"));
                };

                let upstream = entry
                    .target_url
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        (!cfg.default_media_url.is_empty())
                            .then_some(cfg.default_media_url.as_str())
                    });
                let loc = match upstream {
                    Some(url) => {
                        let sep = if url.contains('?') { '&' } else { '?' };
                        format!("{url}{sep}auth={sig}&exp={exp}")
                    }
                    None => format!(
                        "media?id={}&exp={exp}&sig={sig}{token_suffix}",
                        url_encode(id)
                    ),
                };
                Ok(redirect_response(loc, "txt-vfs-hop2"))
            }
            "media" => {
                let id = query
                    .get("id")
                    .copied()
                    .ok_or_else(|| err_invalid("missing id"))?;
                let (state, _) = sync_from_disk(&cfg)?;
                let Some(entry) = state.entries.get(id) else {
                    return Ok(text_response(404, "entry not found"));
                };
                let payload = format!(
                    "CUE-TXT-VFS-MEDIA|id={}|path={}|{}",
                    entry.id,
                    entry.rel_path,
                    String::from_utf8_lossy(DEMO_MP4_BYTES)
                )
                .into_bytes();
                Ok(RouteResponse {
                    status: 200,
                    headers: vec![
                        Header {
                            name: "content-type".to_owned(),
                            value: "video/mp4".to_owned(),
                        },
                        Header {
                            name: "cache-control".to_owned(),
                            value: "no-store".to_owned(),
                        },
                        Header {
                            name: "x-cue-vfs-entry".to_owned(),
                            value: entry.rel_path.clone(),
                        },
                    ],
                    body: payload,
                })
            }
            _ => Ok(text_response(404, "unknown txt-vfs route")),
        }
    }
}

fn root_entry() -> Entry {
    Entry {
        id: ROOT_ID.to_owned(),
        parent_id: None,
        name: String::new(),
        kind: EntryKind::Dir,
        size: 0,
        modified_at: None,
        revision: None,
    }
}

fn to_wit_entry(e: &StoredEntry) -> Entry {
    Entry {
        id: e.id.clone(),
        parent_id: e.parent_id.clone(),
        name: e.name.clone(),
        kind: if e.is_dir {
            EntryKind::Dir
        } else {
            EntryKind::File
        },
        size: e.size,
        modified_at: None,
        revision: Some(e.revision.clone()),
    }
}

fn read_txt(path: &str) -> Result<String, ExtensionError> {
    if !Path::new(path).exists() {
        if path.starts_with("/data/") {
            write_txt(path, STARTER_TREE_TXT)?;
            log_info(format!("initialized starter tree file at {path}"));
            return Ok(STARTER_TREE_TXT.to_owned());
        }
        return Ok(String::new());
    }
    fs::read_to_string(path).map_err(|e| err_internal(format!("read {path}: {e}")))
}

fn write_txt(path: &str, content: &str) -> Result<(), ExtensionError> {
    let target = Path::new(path);
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| err_internal(format!("mkdir parent: {e}")))?;
    }
    let tmp = format!("{path}.tmp");
    fs::write(&tmp, content).map_err(|e| err_internal(format!("write {tmp}: {e}")))?;
    fs::rename(&tmp, target).map_err(|e| err_internal(format!("rename {tmp} -> {path}: {e}")))?;
    Ok(())
}

fn sync_from_disk(cfg: &TxtVfsConfig) -> Result<(PersistedState, Vec<Node>), ExtensionError> {
    let guest_path = resolve_guest_path(&cfg.file)?;
    let text = read_txt(&guest_path)?;
    let nodes = parse_tree(&text).map_err(err_invalid)?;
    let mut state: PersistedState = kv_get_json(KV_STATE_KEY).unwrap_or_default();
    let _ = rebuild_state(&mut state, &nodes, None);
    save_state(&state)?;
    Ok((state, nodes))
}

fn save_state(state: &PersistedState) -> Result<(), ExtensionError> {
    kv_set_json(KV_STATE_KEY, state)
}

fn rebuild_state(
    state: &mut PersistedState,
    nodes: &[Node],
    _tag: Option<(&str, &str)>,
) -> (Vec<StoredEntry>, ()) {
    let mut out = Vec::new();
    let mut new_entries = BTreeMap::new();
    let mut new_path_to_id = BTreeMap::new();
    let mut used_ids: HashSet<String> = HashSet::new();

    collect_entries(
        nodes,
        ROOT_ID,
        "",
        state,
        &mut used_ids,
        &mut new_path_to_id,
        &mut new_entries,
        &mut out,
    );

    state.path_to_id = new_path_to_id;
    state.entries = new_entries;
    (out, ())
}

#[allow(clippy::too_many_arguments)]
fn collect_entries(
    nodes: &[Node],
    parent_id: &str,
    parent_rel: &str,
    state: &mut PersistedState,
    used_ids: &mut HashSet<String>,
    new_path_to_id: &mut BTreeMap<String, String>,
    new_entries: &mut BTreeMap<String, StoredEntry>,
    out: &mut Vec<StoredEntry>,
) {
    for node in nodes {
        let rel = join_rel(parent_rel, &node.name);
        let explicit_id = match &node.kind {
            NodeKind::File { explicit_id, .. } => explicit_id.clone(),
            NodeKind::Dir { .. } => None,
        };
        let id = if let Some(eid) = explicit_id
            && !used_ids.contains(&eid)
        {
            eid
        } else if let Some(existing) = state.path_to_id.get(&rel)
            && !used_ids.contains(existing)
        {
            existing.clone()
        } else {
            loop {
                state.next_id += 1;
                let cand = format!("e{}", state.next_id);
                if !used_ids.contains(&cand) {
                    break cand;
                }
            }
        };
        used_ids.insert(id.clone());
        new_path_to_id.insert(rel.clone(), id.clone());

        let (is_dir, size, target_url) = match &node.kind {
            NodeKind::Dir { .. } => (true, 0, None),
            NodeKind::File {
                size, target_url, ..
            } => (
                false,
                size.unwrap_or_else(|| default_size_for_name(&node.name)),
                target_url.clone(),
            ),
        };
        let revision = fnv_hex(&format!(
            "{rel}|{is_dir}|{size}|{}",
            target_url.as_deref().unwrap_or("")
        ));
        let entry = StoredEntry {
            id: id.clone(),
            parent_id: Some(parent_id.to_owned()),
            name: node.name.clone(),
            rel_path: rel.clone(),
            is_dir,
            size,
            revision,
            target_url,
        };
        new_entries.insert(id.clone(), entry.clone());
        out.push(entry);

        if let NodeKind::Dir { children } = &node.kind {
            collect_entries(
                children,
                &id,
                &rel,
                state,
                used_ids,
                new_path_to_id,
                new_entries,
                out,
            );
        }
    }
}

fn default_size_for_name(name: &str) -> u64 {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".mkv") || lower.ends_with(".mp4") || lower.ends_with(".avi") {
        DEFAULT_VIDEO_SIZE
    } else {
        1024
    }
}

fn validate_name(name: &str) -> Result<(), ExtensionError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
    {
        return Err(err_invalid(format!("invalid entry name: {name:?}")));
    }
    Ok(())
}

fn resolve_dir_path(state: &PersistedState, dir_id: &str) -> Result<String, ExtensionError> {
    if dir_id == ROOT_ID {
        return Ok(String::new());
    }
    let entry = state
        .entries
        .get(dir_id)
        .ok_or_else(|| err_not_found(format!("directory not found: {dir_id}")))?;
    if !entry.is_dir {
        return Err(err_invalid(format!("entry is not a directory: {dir_id}")));
    }
    Ok(entry.rel_path.clone())
}

fn join_rel(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

fn insert_node_at(root: &mut Vec<Node>, parent_rel: &str, node: Node) -> Result<(), ExtensionError> {
    if parent_rel.is_empty() {
        root.push(node);
        return Ok(());
    }
    let mut cur = root;
    for seg in parent_rel.split('/') {
        let next = cur
            .iter_mut()
            .find(|n| n.name == seg && n.is_dir())
            .ok_or_else(|| err_not_found(format!("parent directory not found: {parent_rel}")))?;
        cur = next
            .children_mut()
            .ok_or_else(|| err_invalid("not a directory"))?;
    }
    cur.push(node);
    Ok(())
}

fn take_node_at(root: &mut Vec<Node>, rel: &str) -> Option<Node> {
    let mut segments = rel.split('/').peekable();
    let mut cur = root;
    while let Some(seg) = segments.next() {
        if segments.peek().is_none() {
            let idx = cur.iter().position(|n| n.name == seg)?;
            return Some(cur.remove(idx));
        }
        let next = cur.iter_mut().find(|n| n.name == seg && n.is_dir())?;
        cur = next.children_mut()?;
    }
    None
}

fn synthesize_companion_bytes(name: &str) -> Vec<u8> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".srt") {
        b"1\n00:00:01,000 --> 00:00:04,000\nCue txt-vfs demo subtitle\n".to_vec()
    } else if lower.ends_with(".nfo") {
        b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<movie><title>Demo</title></movie>\n".to_vec()
    } else {
        Vec::new()
    }
}

fn fnv_hex(input: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

fn sign_token(entry_id: &str, exp: i64) -> String {
    fnv_hex(&format!("{SIGN_SECRET}|{entry_id}|{exp}"))
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn redirect_response(location: String, hop: &str) -> RouteResponse {
    RouteResponse {
        status: 302,
        headers: vec![
            Header {
                name: "location".to_owned(),
                value: location,
            },
            Header {
                name: "cache-control".to_owned(),
                value: "no-store".to_owned(),
            },
            Header {
                name: "x-cue-vfs-hop".to_owned(),
                value: hop.to_owned(),
            },
        ],
        body: Vec::new(),
    }
}

fn text_response(status: u16, msg: &str) -> RouteResponse {
    RouteResponse {
        status,
        headers: vec![Header {
            name: "content-type".to_owned(),
            value: "text/plain; charset=utf-8".to_owned(),
        }],
        body: msg.as_bytes().to_vec(),
    }
}

export_extension!(TxtVfs);
