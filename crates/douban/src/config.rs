use serde::Deserialize;

pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1";

#[derive(Debug, Clone, Deserialize)]
pub struct DoubanConfig {
    #[serde(default)]
    pub cookie: String,
    #[serde(default = "default_user_agent")]
    pub user_agent: String,
    #[serde(default = "default_true")]
    pub enable_desktop_fallback: bool,
    #[serde(default)]
    pub wish_sync_enabled: bool,
    #[serde(default)]
    pub wish_sync_cron: String,
    #[serde(default)]
    pub user_mappings: String,
    #[serde(default = "default_initial_mode")]
    pub wish_sync_initial_mode: WishSyncInitialMode,
    #[serde(default = "default_wish_actions")]
    pub wish_sync_actions: WishSyncActions,
    #[serde(default = "default_max_pages")]
    pub wish_sync_max_pages: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WishSyncInitialMode {
    #[default]
    BaselineOnly,
    SyncExisting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WishSyncActions {
    FollowAndRequest,
    FollowOnly,
    #[default]
    RequestOnly,
}

impl WishSyncActions {
    pub fn wants_follow(self) -> bool {
        matches!(self, Self::FollowAndRequest | Self::FollowOnly)
    }

    pub fn wants_request(self) -> bool {
        matches!(self, Self::FollowAndRequest | Self::RequestOnly)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserMapping {
    pub cue_user_id: i64,
    pub douban_uid: String,
}

fn default_user_agent() -> String {
    DEFAULT_USER_AGENT.to_owned()
}

fn default_true() -> bool {
    true
}

fn default_initial_mode() -> WishSyncInitialMode {
    WishSyncInitialMode::BaselineOnly
}

fn default_wish_actions() -> WishSyncActions {
    WishSyncActions::RequestOnly
}

fn default_max_pages() -> u32 {
    5
}

impl Default for DoubanConfig {
    fn default() -> Self {
        Self {
            cookie: String::new(),
            user_agent: default_user_agent(),
            enable_desktop_fallback: true,
            wish_sync_enabled: false,
            wish_sync_cron: String::new(),
            user_mappings: String::new(),
            wish_sync_initial_mode: WishSyncInitialMode::BaselineOnly,
            wish_sync_actions: WishSyncActions::RequestOnly,
            wish_sync_max_pages: default_max_pages(),
        }
    }
}

impl DoubanConfig {
    pub fn effective_user_agent(&self) -> &str {
        let s = self.user_agent.trim();
        if s.is_empty() { DEFAULT_USER_AGENT } else { s }
    }

    pub fn effective_cookie(&self) -> Option<&str> {
        let s = self.cookie.trim();
        if s.is_empty() { None } else { Some(s) }
    }

    pub fn effective_max_pages(&self) -> u32 {
        self.wish_sync_max_pages.clamp(1, 50)
    }

    pub fn parsed_user_mappings(&self) -> Vec<UserMapping> {
        parse_user_mappings(&self.user_mappings)
    }
}

/// Validates a Douban UID for safe single-segment path encoding.
/// Rejects empty strings, slashes, path traversal, whitespace, and control characters.
pub fn is_valid_douban_uid(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() || s.len() > 128 {
        return false;
    }
    if s == "." || s == ".." || s.contains("..") {
        return false;
    }
    !s.chars().any(|c| {
        c == '/' || c == '\\' || c == '?' || c == '#' || c.is_whitespace() || c.is_control()
    })
}

/// Parses textarea user ID mappings (`cue_user_id=douban_uid` per line).
/// Also accepts `:`, `,`, or whitespace as separator and ignores blank lines and `#` comments.
pub fn parse_user_mappings(raw: &str) -> Vec<UserMapping> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed.split('#').next().unwrap_or("").trim();
        if body.is_empty() {
            continue;
        }
        let parts = body
            .split_once('=')
            .or_else(|| body.split_once(':'))
            .or_else(|| body.split_once(','))
            .or_else(|| {
                let mut iter = body.split_whitespace();
                let left = iter.next()?;
                let right = iter.next()?;
                if iter.next().is_some() {
                    return None;
                }
                Some((left, right))
            });
        let Some((left, right)) = parts else {
            continue;
        };
        let Ok(cue_user_id) = left.trim().parse::<i64>() else {
            continue;
        };
        if cue_user_id <= 0 {
            continue;
        }
        let douban_uid = right.trim();
        if !is_valid_douban_uid(douban_uid) {
            continue;
        }
        if !out
            .iter()
            .any(|m: &UserMapping| m.cue_user_id == cue_user_id && m.douban_uid == douban_uid)
        {
            out.push(UserMapping {
                cue_user_id,
                douban_uid: douban_uid.to_owned(),
            });
        }
    }
    out
}
