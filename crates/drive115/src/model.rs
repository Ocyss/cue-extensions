//! Normalized data models and JSON parsers for 115 Web/App/Open API responses.

use std::collections::BTreeMap;

use cue_extension_sdk::{Entry, EntryKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const ROOT_ID: &str = "0";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedEntryMeta {
    pub id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_at: Option<i64>,
    pub pickcode: Option<String>,
    pub sha1: Option<String>,
}

impl CachedEntryMeta {
    pub fn to_wit_entry(&self) -> Entry {
        let revision = self
            .sha1
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|sha| format!("sha1:{sha}"))
            .or_else(|| {
                self.modified_at
                    .map(|ts| format!("m:{ts}:s:{}", self.size))
            });
        Entry {
            id: self.id.clone(),
            parent_id: self.parent_id.clone(),
            name: self.name.clone(),
            kind: if self.is_dir {
                EntryKind::Dir
            } else {
                EntryKind::File
            },
            size: self.size,
            modified_at: self.modified_at.map(|ts| {
                // Normalize unix seconds to unix milliseconds for Cue WIT contract.
                if ts > 0 && ts < 10_000_000_000 {
                    ts * 1000
                } else {
                    ts
                }
            }),
            revision,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedDownUrl {
    pub url: String,
    pub cookie_header: Option<String>,
    pub user_agent: String,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserSpaceInfo {
    pub user_label: String,
    pub used_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
}

/// Unified Schema Action JSON response understood by Cue's `<SchemaActionField>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_args: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail_args: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<ActionImage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poll_after_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionImage {
    pub kind: String,
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
}

pub fn json_str(val: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(v) = val.get(*key) {
            if let Some(s) = v.as_str() {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            } else if let Some(n) = v.as_i64() {
                return Some(n.to_string());
            } else if let Some(n) = v.as_u64() {
                return Some(n.to_string());
            }
        }
    }
    None
}

pub fn json_u64(val: &Value, keys: &[&str]) -> Option<u64> {
    for key in keys {
        if let Some(v) = val.get(*key) {
            if let Some(n) = v.as_u64() {
                return Some(n);
            }
            if let Some(n) = v.as_i64()
                && n >= 0
            {
                return Some(n as u64);
            }
            if let Some(s) = v.as_str()
                && let Ok(n) = s.trim().parse::<u64>()
            {
                return Some(n);
            }
        }
    }
    None
}

pub fn json_i64(val: &Value, keys: &[&str]) -> Option<i64> {
    for key in keys {
        if let Some(v) = val.get(*key) {
            if let Some(n) = v.as_i64() {
                return Some(n);
            }
            if let Some(n) = v.as_u64() {
                return i64::try_from(n).ok();
            }
            if let Some(s) = v.as_str()
                && let Ok(n) = s.trim().parse::<i64>()
            {
                return Some(n);
            }
        }
    }
    None
}

/// Parses a single item from `webapi.115.com/files` or `proapi.115.com/open/ufile/files`.
///
/// 115 Web API convention (NOTE: Web API items ALSO include `fc` = 0/1!):
/// - File: has `fid` (file ID), `cid` (parent folder ID, NO `pid`), `n` (name), `s` (size), `pc` (pickcode), `sha` (sha1), `te` (mtime)
/// - Folder: NO `fid` (or `"0"`), has `cid` (this folder's ID), `pid` (parent folder ID), `n` (name), `pc` (pickcode), `te` (mtime)
///
/// 115 Open API convention:
/// - `fn` (name, NOT `n`), `fid` (entry ID), `pid` (parent ID), `fc` (`"0"` dir / `"1"` file), `fs` (size), `pc` (pickcode), `sha1`, `upt` (mtime)
pub fn parse_115_list_item(item: &Value, fallback_parent_id: &str) -> Option<CachedEntryMeta> {
    // Open API format uses `fn` (name) + `fid` + `pid` + `fc` (and never `n`).
    // Do NOT discriminate on `fc` alone: `webapi.115.com/files` ALSO returns `fc: 0|1`,
    // where file entries carry their real parent folder ID in `cid` (with no `pid`).
    if let Some(open_name) = json_str(item, &["fn"])
        && json_str(item, &["n"]).is_none()
    {
        let id = json_str(item, &["fid", "cid"])?;
        let is_dir = json_str(item, &["fc"]).is_some_and(|fc| fc == "0");
        let parent_id = json_str(item, &["pid"]).or_else(|| Some(fallback_parent_id.to_owned()));
        let size = if is_dir {
            0
        } else {
            json_u64(item, &["fs", "s", "file_size"]).unwrap_or(0)
        };
        let modified_at = json_i64(item, &["upt", "te", "tp", "utime"]);
        let pickcode = json_str(item, &["pc", "pick_code"]);
        let sha1 = json_str(item, &["sha1", "sha"]);
        return Some(CachedEntryMeta {
            id,
            parent_id,
            name: open_name,
            is_dir,
            size,
            modified_at,
            pickcode,
            sha1,
        });
    }

    // Web / App API format: presence of non-empty `fid` distinguishes files from directories.
    let fid = json_str(item, &["fid"]).filter(|s| s != "0");
    let cid = json_str(item, &["cid"]);
    let pid = json_str(item, &["pid"]);
    let name = json_str(item, &["n", "fn", "file_name"])?;

    let (id, parent_id, is_dir) = if let Some(file_id) = fid {
        // Web API file: `fid` is file ID and `cid` is the direct parent folder ID.
        let parent = cid
            .or(pid)
            .unwrap_or_else(|| fallback_parent_id.to_owned());
        (file_id, Some(parent), false)
    } else {
        // Web API folder: `cid` is folder ID and `pid` is the direct parent folder ID.
        let dir_id = cid?;
        let parent = pid.unwrap_or_else(|| fallback_parent_id.to_owned());
        (dir_id, Some(parent), true)
    };

    let size = if is_dir {
        0
    } else {
        json_u64(item, &["s", "fs", "file_size"]).unwrap_or(0)
    };
    let modified_at = json_i64(item, &["te", "t", "tp", "upt", "utime"]);
    let pickcode = json_str(item, &["pc", "pick_code"]);
    let sha1 = json_str(item, &["sha", "sha1"]);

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

pub fn root_entry() -> Entry {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_web_file_and_folder_entries_with_fc_field() {
        // Real `webapi.115.com/files?show_dir=0&cur=0` file response includes `fc: 1`
        // and carries the real nested parent folder ID in `cid` (no `pid`).
        let file_json = json!({
            "fid": "3580998387530466878",
            "cid": "3511443470105445948",
            "fc": 1,
            "n": "灵境行者 - S01E16 - 第 16 集.mkv",
            "s": 764774264_u64,
            "pc": "aym0ouc8fs57kh45y",
            "sha": "DEADBEEF",
            "te": "1796904273"
        });
        let file = parse_115_list_item(&file_json, "3398026366430478197").expect("file");
        assert!(!file.is_dir);
        assert_eq!(file.id, "3580998387530466878");
        assert_eq!(file.parent_id.as_deref(), Some("3511443470105445948"));
        assert_eq!(file.size, 764_774_264);
        assert_eq!(file.pickcode.as_deref(), Some("aym0ouc8fs57kh45y"));
        assert_eq!(file.to_wit_entry().modified_at, Some(1_796_904_273_000));

        // Real `webapi.115.com/files?show_dir=1` folder response includes `fc: 0`, `cid`, `pid`, `n`.
        let dir_json = json!({
            "cid": "3581675422024205469",
            "pid": "3397679287363435934",
            "fc": 0,
            "n": "国漫",
            "pc": "fa76wq6wc918fl4h5y",
            "te": 1710000100
        });
        let dir = parse_115_list_item(&dir_json, "0").expect("dir");
        assert!(dir.is_dir);
        assert_eq!(dir.id, "3581675422024205469");
        assert_eq!(dir.parent_id.as_deref(), Some("3397679287363435934"));
        assert_eq!(dir.size, 0);
    }

    #[test]
    fn parses_open_api_entries() {
        let item = json!({
            "fid": "8899",
            "pid": "77",
            "fc": "1",
            "fn": "Episode.S01E01.mp4",
            "fs": 123456,
            "pc": "openpc1",
            "sha1": "AABBCC",
            "upt": 1720000000
        });
        let entry = parse_115_list_item(&item, "0").expect("open file");
        assert!(!entry.is_dir);
        assert_eq!(entry.id, "8899");
        assert_eq!(entry.parent_id.as_deref(), Some("77"));
        assert_eq!(entry.name, "Episode.S01E01.mp4");
        assert_eq!(entry.size, 123456);

        let dir_item = json!({
            "fid": "5566",
            "pid": "77",
            "fc": "0",
            "fn": "Season 1",
            "pc": "openpcdir",
            "upt": 1720000000
        });
        let dir = parse_115_list_item(&dir_item, "0").expect("open dir");
        assert!(dir.is_dir);
        assert_eq!(dir.id, "5566");
        assert_eq!(dir.parent_id.as_deref(), Some("77"));
        assert_eq!(dir.name, "Season 1");
    }
}
