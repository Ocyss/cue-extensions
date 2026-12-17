//! Official 115 Cloud Drive VFS extension (`cue.drive.115`) for Cue.
//!
//! Implements `cue:extension@0.1.0` (`storage-http-extension`):
//! - Multi-instance 115 accounts (Cookie QR login, manual Cookie, or Open Platform PKCE OAuth)
//! - Schema-driven interactive QR login and live configuration validation / ETA estimation
//! - Full VFS browsing, flat recursive subtree scanning, single-call ancestor resolution,
//!   Range `read_bytes`, idempotent writes, incremental watching via 115 life events,
//!   and proxied / 302 playback.

mod api;
mod cipher;
mod config;
mod model;
mod vfs;

use cue_extension_sdk::{
    export_extension,
    prelude::{t, ErrorCode, ExtensionError},
    BatchItemResult, BatchRenameItem, CardLevel, ChangeBatch, Entry, ExtensionGuest,
    HttpRouteGuest, ListPage, PlaybackRequest, PlaybackTarget, RouteRequest, RouteResponse,
    StatusCard, StatusCardsGuest, StorageGuest,
};

use config::{format_bytes, Drive115Config};

struct Drive115;

impl ExtensionGuest for Drive115 {
    fn health() -> Result<String, ExtensionError> {
        let cfg = Drive115Config::load()?;
        if cfg.auth_mode_enum().is_open() {
            let info = api::open::user_space_info(&cfg)?;
            match (info.used_bytes, info.total_bytes) {
                (Some(used), Some(total)) => Ok(t!(
                    "health.ok_open",
                    user = info.user_label,
                    used = format_bytes(used),
                    total = format_bytes(total)
                )),
                _ => Ok(t!("health.ok_open_basic", user = info.user_label)),
            }
        } else {
            let info = api::cookie::user_space_info(&cfg)?;
            match (info.used_bytes, info.total_bytes) {
                (Some(used), Some(total)) => Ok(t!(
                    "health.ok_cookie",
                    uid = info.user_label,
                    used = format_bytes(used),
                    total = format_bytes(total)
                )),
                _ => Ok(t!("health.ok_cookie_basic", uid = info.user_label)),
            }
        }
    }
}

impl StatusCardsGuest for Drive115 {
    fn list_cards() -> Result<Vec<StatusCard>, ExtensionError> {
        let cfg = match Drive115Config::load() {
            Ok(c) => c,
            Err(err) => {
                return Ok(vec![StatusCard {
                    key: "config".to_owned(),
                    level: CardLevel::Warn,
                    kind: "warn".to_owned(),
                    title: "Configuration Required".to_owned(),
                    subtitle: Some(err.message),
                    progress: None,
                    used_bytes: None,
                    total_bytes: None,
                }]);
            }
        };

        let info_res = if cfg.auth_mode_enum().is_open() {
            api::open::user_space_info(&cfg)
        } else {
            api::cookie::user_space_info(&cfg)
        };

        match info_res {
            Ok(info) => {
                let (subtitle, progress) = match (info.used_bytes, info.total_bytes) {
                    (Some(used), Some(total)) if total > 0 => (
                        Some(format!("{} / {}", format_bytes(used), format_bytes(total))),
                        Some((used as f64 / total as f64).clamp(0.0, 1.0)),
                    ),
                    (Some(used), _) => (Some(format_bytes(used)), None),
                    _ => (None, None),
                };
                Ok(vec![StatusCard {
                    key: "storage".to_owned(),
                    level: CardLevel::Info,
                    kind: "storage".to_owned(),
                    title: info.user_label,
                    subtitle,
                    progress,
                    used_bytes: info.used_bytes,
                    total_bytes: info.total_bytes,
                }])
            }
            Err(err) => {
                let is_auth = matches!(err.code, ErrorCode::AuthRequired);
                Ok(vec![StatusCard {
                    key: if is_auth { "auth" } else { "status" }.to_owned(),
                    level: if is_auth {
                        CardLevel::Error
                    } else {
                        CardLevel::Warn
                    },
                    kind: if is_auth { "error" } else { "warn" }.to_owned(),
                    title: if is_auth {
                        "Authentication Expired".to_owned()
                    } else {
                        "Status Check Failed".to_owned()
                    },
                    subtitle: Some(err.message),
                    progress: None,
                    used_bytes: None,
                    total_bytes: None,
                }])
            }
        }
    }
}

impl StorageGuest for Drive115 {
    fn root() -> Result<Entry, ExtensionError> {
        vfs::root()
    }

    fn resolve_path(path: String) -> Result<Entry, ExtensionError> {
        vfs::resolve_path(path)
    }

    fn stat(entry_id: String) -> Result<Option<Entry>, ExtensionError> {
        vfs::stat(entry_id)
    }

    fn list_dir(parent_id: String, cursor: Option<String>) -> Result<ListPage, ExtensionError> {
        vfs::list_dir(parent_id, cursor)
    }

    fn list_subtree_flat(
        root_id: String,
        cursor: Option<String>,
    ) -> Result<ListPage, ExtensionError> {
        vfs::list_subtree_flat(root_id, cursor)
    }

    fn resolve_ancestors(entry_id: String) -> Result<Vec<Entry>, ExtensionError> {
        vfs::resolve_ancestors(entry_id)
    }

    fn read_bytes(entry_id: String, offset: u64, limit: u32) -> Result<Vec<u8>, ExtensionError> {
        vfs::read_bytes(entry_id, offset, limit)
    }

    fn mkdir(parent_id: String, name: String) -> Result<Entry, ExtensionError> {
        vfs::mkdir(parent_id, name)
    }

    fn move_entry(
        entry_id: String,
        dest_parent_id: String,
        new_name: String,
        operation_id: String,
    ) -> Result<Entry, ExtensionError> {
        vfs::move_entry(entry_id, dest_parent_id, new_name, operation_id)
    }

    fn batch_move(
        entry_ids: Vec<String>,
        dest_parent_id: String,
        operation_id: String,
    ) -> Result<Vec<BatchItemResult>, ExtensionError> {
        vfs::batch_move(entry_ids, dest_parent_id, operation_id)
    }

    fn batch_rename(
        items: Vec<BatchRenameItem>,
        operation_id: String,
    ) -> Result<Vec<BatchItemResult>, ExtensionError> {
        vfs::batch_rename(items, operation_id)
    }

    fn remove_entry(entry_id: String, operation_id: String) -> Result<(), ExtensionError> {
        vfs::remove_entry(entry_id, operation_id)
    }

    fn list_changes(cursor: Option<String>) -> Result<ChangeBatch, ExtensionError> {
        vfs::list_changes(cursor)
    }

    fn resolve_playback(req: PlaybackRequest) -> Result<PlaybackTarget, ExtensionError> {
        vfs::resolve_playback(req)
    }
}

impl HttpRouteGuest for Drive115 {
    fn handle(req: RouteRequest) -> Result<RouteResponse, ExtensionError> {
        let cfg = Drive115Config::load().unwrap_or_default();
        if req.path.trim_matches('/') == "config/validate" {
            return api::validate::handle_validate(&req, &cfg);
        }
        api::qr::handle_route(&req, &cfg)
    }
}

export_extension!(Drive115);

#[cfg(test)]
mod tests {
    use serde_json::Value;

    #[test]
    fn schema_and_locales_are_valid_and_in_parity() {
        let schema: Value =
            serde_json::from_str(include_str!("../schema.json")).expect("valid schema.json");
        assert!(schema.get("x-cue-multi-instance").is_none());
        assert!(schema.get("x-cue-allowed-hosts").is_none());
        assert!(schema.get("x-cue-storage").is_none());

        let en: Value =
            serde_json::from_str(include_str!("../locales/en.json")).expect("valid en.json");
        let zh: Value =
            serde_json::from_str(include_str!("../locales/zh-CN.json")).expect("valid zh-CN.json");
        let mut en_keys = Vec::new();
        let mut zh_keys = Vec::new();
        collect_leaf_keys(&en, "", &mut en_keys);
        collect_leaf_keys(&zh, "", &mut zh_keys);
        en_keys.sort();
        zh_keys.sort();
        assert_eq!(en_keys, zh_keys, "en.json and zh-CN.json keys must match");
    }

    fn collect_leaf_keys(val: &Value, prefix: &str, out: &mut Vec<String>) {
        if let Some(obj) = val.as_object() {
            for (k, v) in obj {
                let next = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                collect_leaf_keys(v, &next, out);
            }
        } else {
            out.push(prefix.to_owned());
        }
    }
}
