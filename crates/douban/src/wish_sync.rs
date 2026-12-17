//! Read-only Douban wishlist (`status=mark`) sync engine.
use cue_extension_sdk::t;
use std::collections::{BTreeMap, HashSet};

use cue_extension_sdk::prelude::{
    ErrorCode, ExtensionError, ExternalId, MediaKind, err, host, kv_set_json, url_encode,
};
use serde::{Deserialize, Serialize};

use crate::{
    client::{StringOrInt, get_rexxar_json},
    config::{DoubanConfig, UserMapping, WishSyncActions, WishSyncInitialMode},
    protocol::{MOBILE_HOST, extract_subject_id},
    scraper::parse_media_kind,
};

const WISH_PAGE_SIZE: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WishEntry {
    pub sid: String,
    pub kind: MediaKind,
}

#[derive(Debug, Clone, Default)]
pub struct WishFetchOutcome {
    pub entries: Vec<WishEntry>,
    /// True for a cleanly read window, including the configured page limit.
    pub complete: bool,
    pub unrecognized_count: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WishItemState {
    #[serde(default)]
    pub follow_done: bool,
    #[serde(skip)]
    unreadable: bool,
    #[serde(default)]
    pub follow_pending: bool,
    #[serde(default)]
    pub request_pending: bool,
    #[serde(default)]
    pub request_done: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserSyncState {
    #[serde(default)]
    pub baseline_complete: bool,
    #[serde(default)]
    pub items: BTreeMap<String, WishItemState>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncRunReport {
    pub uids_fetched: usize,
    pub users_processed: usize,
    pub follows_succeeded: usize,
    pub requests_succeeded: usize,
    pub action_failures: usize,
    pub state_errors: usize,
    pub uid_failures: usize,
}

#[derive(Debug, Deserialize)]
struct InterestsResponse {
    #[serde(default)]
    total: Option<usize>,
    #[serde(default)]
    interests: Option<Vec<InterestRecord>>,
}

#[derive(Debug, Deserialize)]
struct InterestRecord {
    #[serde(default)]
    subject: Option<InterestSubject>,
}

#[derive(Debug, Deserialize)]
struct InterestSubject {
    #[serde(default)]
    id: Option<StringOrInt>,
    #[serde(rename = "type", default)]
    kind: Option<String>,
}

pub fn state_kv_key(cue_user_id: i64, douban_uid: &str) -> String {
    format!("wish_sync:v1:u{cue_user_id}:d{douban_uid}")
}

/// Groups mappings by `douban_uid` so each distinct Douban UID is fetched at most once per run.
pub fn group_mappings_by_uid(mappings: &[UserMapping]) -> BTreeMap<String, Vec<i64>> {
    let mut grouped: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for m in mappings {
        let users = grouped.entry(m.douban_uid.clone()).or_default();
        if !users.contains(&m.cue_user_id) {
            users.push(m.cue_user_id);
        }
    }
    grouped
}

/// Runs a full read-only wishlist sync cycle for all configured user mappings.
pub fn sync_all(cfg: &DoubanConfig) -> Result<String, ExtensionError> {
    if !cfg.wish_sync_enabled {
        return Err(err(ErrorCode::InvalidArg, t!("wishlist.disabled")));
    }
    let mappings = cfg.parsed_user_mappings();
    if mappings.is_empty() {
        return Err(err(ErrorCode::InvalidArg, t!("wishlist.mappings")));
    }

    let grouped = group_mappings_by_uid(&mappings);
    let mut report = SyncRunReport::default();

    let mut failure = None;
    let mut skipped = 0;
    for (uid, cue_users) in grouped {
        let outcome = match fetch_user_wishlist(cfg, &uid, cfg.effective_max_pages()) {
            Ok(o) => {
                report.uids_fetched += 1;
                o
            }
            Err(e) => {
                report.uid_failures += 1;
                failure = Some(e.code);
                if matches!(e.code, ErrorCode::AuthRequired | ErrorCode::RateLimited) {
                    break;
                }
                continue;
            }
        };
        skipped += outcome.unrecognized_count;
        for cue_user_id in cue_users {
            let key = state_kv_key(cue_user_id, &uid);
            let mut state: UserSyncState = match host::kv_get(&key) {
                None => UserSyncState::default(),
                Some(bytes) => match serde_json::from_slice(&bytes) {
                    Ok(state) => state,
                    Err(_) => {
                        report.state_errors += 1;
                        continue;
                    }
                },
            };
            // The mapping key holds the initial snapshot. Later actions update only one subject.
            let item_key = |sid: &str| format!("wish_item:v1:u{cue_user_id}:s{sid}:d{uid}");
            let building_baseline = !state.baseline_complete
                && cfg.wish_sync_initial_mode == WishSyncInitialMode::BaselineOnly;
            for entry in &outcome.entries {
                if building_baseline
                    || state
                        .items
                        .get(&entry.sid)
                        .is_some_and(|item| item.follow_done && item.request_done)
                {
                    continue;
                }
                if let Some(bytes) = host::kv_get(&item_key(&entry.sid)) {
                    match serde_json::from_slice(&bytes) {
                        Ok(item) => {
                            state.items.insert(entry.sid.clone(), item);
                        }
                        Err(_) => {
                            state.items.entry(entry.sid.clone()).or_default().unreadable = true;
                        }
                    }
                }
            }
            let stats = apply_wishlist_to_user(
                cue_user_id,
                &outcome,
                cfg.wish_sync_initial_mode,
                cfg.wish_sync_actions,
                &mut state,
                |user_id, kind, sid| {
                    let target = host::MediaTarget::External(host::ExternalMediaTarget {
                        kind,
                        external_ids: vec![ExternalId {
                            namespace: "douban".to_owned(),
                            value: sid.to_owned(),
                        }],
                    });
                    host::set_follow(user_id, &target, true).map(|_| ())
                },
                |user_id, kind, sid| {
                    let target = host::MediaTarget::External(host::ExternalMediaTarget {
                        kind,
                        external_ids: vec![ExternalId {
                            namespace: "douban".to_owned(),
                            value: sid.to_owned(),
                        }],
                    });
                    host::set_request(user_id, &target, None, true).map(|_| ())
                },
                |state, sid| match sid {
                    Some(sid) => kv_set_json(&item_key(sid), &state.items[sid]),
                    None if building_baseline => kv_set_json(&key, state),
                    None => kv_set_json(
                        &key,
                        &UserSyncState {
                            baseline_complete: true,
                            ..Default::default()
                        },
                    ),
                },
            );
            report.state_errors += stats.state_errors;
            report.users_processed += 1;
            report.follows_succeeded += stats.follows_succeeded;
            report.requests_succeeded += stats.requests_succeeded;
            report.action_failures += stats.action_failures;
        }
    }

    let summary = t!(
        "wishlist.summary",
        users = report.users_processed,
        lists = report.uids_fetched,
        requests = report.requests_succeeded,
        follows = report.follows_succeeded,
        actions = report.action_failures,
        fetches = report.uid_failures,
        states = report.state_errors,
        skipped = skipped,
    );
    if let Some(code) = failure {
        let key = match code {
            ErrorCode::AuthRequired => "wishlist.login",
            ErrorCode::RateLimited => "wishlist.limited",
            _ => "wishlist.incomplete",
        };
        return Err(err(code, t!(key, summary = summary)));
    }
    if report.action_failures + report.state_errors > 0 {
        return Err(err(ErrorCode::Internal, summary));
    }
    Ok(summary)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct UserApplyStats {
    pub follows_succeeded: usize,
    pub requests_succeeded: usize,
    pub action_failures: usize,
    pub state_errors: usize,
}

/// State-transition core for applying a fetched wishlist snapshot to one Cue user.
///
/// - Never revokes existing follows or requests on empty/missing/removed items.
/// - In `BaselineOnly` mode, records existing items without invoking actions and only marks
///   `baseline_complete = true` when the snapshot is complete.
/// - Records `follow_done` and `request_done` independently so retries only replay failed actions.
pub fn apply_wishlist_to_user<FFollow, FRequest>(
    cue_user_id: i64,
    outcome: &WishFetchOutcome,
    initial_mode: WishSyncInitialMode,
    actions: WishSyncActions,
    state: &mut UserSyncState,
    mut on_follow: FFollow,
    mut on_request: FRequest,
    mut save: impl FnMut(&UserSyncState, Option<&str>) -> Result<(), ExtensionError>,
) -> UserApplyStats
where
    FFollow: FnMut(i64, MediaKind, &str) -> Result<(), ExtensionError>,
    FRequest: FnMut(i64, MediaKind, &str) -> Result<(), ExtensionError>,
{
    let mut stats = UserApplyStats::default();

    if !outcome.complete {
        return stats;
    }
    let baseline = !state.baseline_complete && initial_mode == WishSyncInitialMode::BaselineOnly;
    if baseline {
        for entry in &outcome.entries {
            let item = state.items.entry(entry.sid.clone()).or_default();
            item.follow_done = true;
            item.request_done = true;
        }
    } else {
        for entry in &outcome.entries {
            let sid = entry.sid.as_str();
            if state.items.get(sid).is_some_and(|item| item.unreadable) {
                stats.state_errors += 1;
                continue;
            }
            for follow in [true, false] {
                if follow && (entry.kind != MediaKind::Tv || !actions.wants_follow())
                    || !follow && !actions.wants_request()
                {
                    continue;
                }
                let item = state.items.entry(entry.sid.clone()).or_default();
                let previous = item.clone();
                let (done, pending) = if follow {
                    (item.follow_done, &mut item.follow_pending)
                } else {
                    (item.request_done, &mut item.request_pending)
                };
                if done {
                    continue;
                }
                if *pending {
                    stats.state_errors += 1;
                    continue;
                }
                // Persist only this action before dispatch. A lost commit must not replay it.
                *pending = true;
                let in_flight = item.clone();
                if save(state, Some(sid)).is_err() {
                    state.items.insert(entry.sid.clone(), previous);
                    stats.state_errors += 1;
                    return stats;
                }
                let result = if follow {
                    on_follow(cue_user_id, entry.kind, sid)
                } else {
                    on_request(cue_user_id, entry.kind, sid)
                };
                let item = state.items.get_mut(sid).unwrap();
                if follow {
                    item.follow_pending = false;
                    item.follow_done = result.is_ok();
                    stats.follows_succeeded += usize::from(result.is_ok());
                } else {
                    item.request_pending = false;
                    item.request_done = result.is_ok();
                    stats.requests_succeeded += usize::from(result.is_ok());
                }
                stats.action_failures += usize::from(result.is_err());
                if save(state, Some(sid)).is_err() {
                    state.items.insert(entry.sid.clone(), in_flight);
                    stats.state_errors += 1;
                    return stats;
                }
            }
        }
    }
    if !state.baseline_complete && stats.action_failures == 0 && stats.state_errors == 0 {
        state.baseline_complete = true;
        if save(state, None).is_err() {
            state.baseline_complete = false;
            stats.state_errors += 1;
        }
    }

    stats
}

pub fn fetch_user_wishlist(
    cfg: &DoubanConfig,
    uid: &str,
    max_pages: u32,
) -> Result<WishFetchOutcome, ExtensionError> {
    let encoded_uid = url_encode(uid);
    let path = format!("user/{encoded_uid}/interests");
    let referer = format!("{MOBILE_HOST}/mine/movie");

    read_window(max_pages, |start| {
        let params = [
            ("status", "mark".to_owned()),
            ("start", start.to_string()),
            ("count", WISH_PAGE_SIZE.to_string()),
        ];
        get_rexxar_json(cfg, &path, &referer, &params)
    })
}

fn read_window(
    max_pages: u32,
    mut fetch: impl FnMut(usize) -> Result<InterestsResponse, ExtensionError>,
) -> Result<WishFetchOutcome, ExtensionError> {
    let mut outcome = WishFetchOutcome::default();
    let mut seen = HashSet::new();
    let mut start = 0;
    let mut total = None;
    for _ in 0..max_pages {
        let resp = fetch(start)?;
        total = resp.total.or(total);
        let interests = resp
            .interests
            .ok_or_else(|| err(ErrorCode::Network, "Missing interests"))?;
        if interests.is_empty() {
            if total.is_some_and(|n| start < n) {
                return Err(err(ErrorCode::Network, "Premature end of wishlist"));
            }
            break;
        }
        start += interests.len();
        let before = seen.len();
        let mut has_media = false;
        for record in interests {
            let invalid = || err(ErrorCode::Network, "Malformed wishlist subject");
            let subject = record.subject.ok_or_else(invalid)?;
            let Some(kind) = parse_media_kind(subject.kind.as_deref().ok_or_else(invalid)?) else {
                outcome.unrecognized_count += 1;
                continue;
            };
            has_media = true;
            let sid = subject
                .id
                .and_then(|id| extract_subject_id(&id.0))
                .ok_or_else(invalid)?;
            if seen.insert(sid.clone()) {
                outcome.entries.push(WishEntry { sid, kind });
            }
        }
        if has_media && seen.len() == before {
            return Err(err(ErrorCode::Network, "Repeated wishlist page"));
        }
        if total.is_some_and(|n| start >= n) {
            break;
        }
    }
    outcome.complete = true;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> InterestsResponse {
        serde_json::from_str(
            r#"{"total":30,"interests":[
            {"subject":{"id":"1292052","type":"movie"}},
            {"subject":{"id":"42","type":"other"}}
        ]}"#,
        )
        .unwrap()
    }

    #[test]
    fn bounded_window_is_complete_but_interruption_is_not() {
        let window = read_window(1, |_| Ok(page())).unwrap();
        assert!(window.complete);
        assert_eq!(window.unrecognized_count, 1);
        assert_eq!(window.entries.len(), 1);
        let failure = read_window(2, |offset| match offset {
            0 => Ok(page()),
            2 => Err(err(ErrorCode::RateLimited, "stop")),
            _ => panic!("offset must count filtered subjects"),
        })
        .unwrap_err();
        assert!(matches!(failure.code, ErrorCode::RateLimited));
        assert!(read_window(2, |_| Ok(page())).is_err());
    }

    #[test]
    fn movie_request_is_not_replayed_after_lost_commit() {
        let window = read_window(1, |_| Ok(page())).unwrap();
        let mut durable = None;
        let stats = apply_wishlist_to_user(
            1,
            &window,
            WishSyncInitialMode::SyncExisting,
            WishSyncActions::FollowAndRequest,
            &mut UserSyncState::default(),
            |_, _, _| panic!("cannot follow movies"),
            |_, _, _| Ok(()),
            |state, _| {
                if durable.is_some() {
                    return Err(err(ErrorCode::Internal, "commit failed"));
                }
                durable = Some(state.clone());
                Ok(())
            },
        );
        assert_eq!(stats.requests_succeeded, 1);
        assert_eq!(stats.state_errors, 1);
        let mut state = durable.unwrap();
        assert!(!state.baseline_complete);
        let retry = apply_wishlist_to_user(
            1,
            &window,
            WishSyncInitialMode::SyncExisting,
            WishSyncActions::FollowAndRequest,
            &mut state,
            |_, _, _| panic!("cannot follow movies"),
            |_, _, _| panic!("request may have been cancelled"),
            |_, _| Ok(()),
        );
        assert_eq!(retry.state_errors, 1);
        assert!(!state.baseline_complete);
    }

    #[test]
    fn interrupted_follow_does_not_block_request_or_next_subject() {
        let mut window = read_window(1, |_| Ok(page())).unwrap();
        window.entries.insert(
            0,
            WishEntry {
                sid: "26647087".into(),
                kind: MediaKind::Tv,
            },
        );
        let mut state = UserSyncState {
            baseline_complete: true,
            ..Default::default()
        };
        let mut checkpoint = None;
        apply_wishlist_to_user(
            1,
            &window,
            WishSyncInitialMode::BaselineOnly,
            WishSyncActions::FollowAndRequest,
            &mut state,
            |_, _, _| Ok(()),
            |_, _, _| Ok(()),
            |state, sid| {
                if checkpoint.is_none() {
                    assert_eq!(sid, Some("26647087"));
                    checkpoint = Some(state.clone());
                }
                Ok(())
            },
        );
        // Reopen exactly the durable snapshot at the first dispatch, before any result.
        let mut restored = checkpoint.unwrap();
        let mut requested = Vec::new();
        let stats = apply_wishlist_to_user(
            1,
            &window,
            WishSyncInitialMode::BaselineOnly,
            WishSyncActions::FollowAndRequest,
            &mut restored,
            |_, _, _| panic!("uncertain follow must not replay"),
            |_, _, sid| {
                requested.push(sid.to_owned());
                Ok(())
            },
            |_, sid| {
                assert!(sid.is_some(), "must not rewrite baseline");
                Ok(())
            },
        );
        assert_eq!(stats.state_errors, 1);
        assert_eq!(requested, ["26647087", "1292052"]);
        apply_wishlist_to_user(
            1,
            &window,
            WishSyncInitialMode::BaselineOnly,
            WishSyncActions::FollowAndRequest,
            &mut restored,
            |_, _, _| panic!(),
            |_, _, _| panic!(),
            |_, _| panic!("no changes to persist"),
        );
    }
}
