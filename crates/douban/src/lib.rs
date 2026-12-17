pub mod charts;
pub mod client;
pub mod config;
mod person;
pub mod protocol;
pub mod scraper;
pub mod wish_sync;

use cue_extension_sdk::t;
use cue_extension_sdk::{
    Chart, ChartItem, DiscoveryGuest, ExtensionGuest, ScrapeQuery, ScrapedMedia, ScrapedSeason,
    ScraperGuest, SearchHit, export_extension,
    prelude::{ExtensionError, MediaKind, config_or_default},
};

use crate::{client::get_rexxar_json, config::DoubanConfig, protocol::MOBILE_HOST};

struct DoubanExtension;

impl ExtensionGuest for DoubanExtension {
    fn health() -> Result<String, ExtensionError> {
        let cfg: DoubanConfig = config_or_default();
        let referer = format!("{MOBILE_HOST}/subject_collection/movie_top250");
        let params = [("start", "0".to_owned()), ("count", "1".to_owned())];
        let _: serde_json::Value = get_rexxar_json(
            &cfg,
            "subject_collection/movie_top250/items",
            &referer,
            &params,
        )
        .map_err(|e| cue_extension_sdk::prelude::err(e.code, t!("wishlist.health_error")))?;
        if cfg.effective_cookie().is_some() {
            Ok(t!("wishlist.cookie"))
        } else {
            Ok(t!("wishlist.anonymous"))
        }
    }
}

impl cue_extension_sdk::IdentityGuest for DoubanExtension {
    fn resolve_person(
        query: cue_extension_sdk::PersonIdentityQuery,
    ) -> Result<Vec<cue_extension_sdk::prelude::ExternalId>, ExtensionError> {
        person::resolve(query)
    }

    fn resolve(
        query: cue_extension_sdk::IdentityQuery,
    ) -> Result<Vec<cue_extension_sdk::prelude::ExternalId>, ExtensionError> {
        if query.source.namespace != "douban" || !query.targets.iter().any(|ns| ns == "imdb") {
            return Ok(Vec::new());
        }
        scraper::resolve_identity(&config_or_default(), &query.source.value, query.kind)
    }
}

impl ScraperGuest for DoubanExtension {
    fn search(query: ScrapeQuery, limit: u32) -> Result<Vec<SearchHit>, ExtensionError> {
        let cfg: DoubanConfig = config_or_default();
        scraper::search_subjects(&cfg, &query, limit)
    }

    fn get_details(
        external_id: String,
        kind: MediaKind,
        season: Option<i32>,
        episode: Option<i32>,
        _languages: Vec<String>,
    ) -> Result<ScrapedMedia, ExtensionError> {
        let cfg: DoubanConfig = config_or_default();
        scraper::get_subject_details(&cfg, &external_id, kind, season, episode)
    }

    fn get_season_episodes(
        external_id: String,
        season_number: i32,
        _languages: Vec<String>,
    ) -> Result<ScrapedSeason, ExtensionError> {
        let cfg: DoubanConfig = config_or_default();
        scraper::get_season_guide(&cfg, &external_id, season_number)
    }

    fn scrape(query: ScrapeQuery) -> Result<Option<ScrapedMedia>, ExtensionError> {
        let cfg: DoubanConfig = config_or_default();
        scraper::scrape_media(&cfg, &query)
    }
}

impl DiscoveryGuest for DoubanExtension {
    fn list_charts() -> Result<Vec<Chart>, ExtensionError> {
        Ok(charts::list_charts())
    }

    fn get_chart(id: String, limit: u32) -> Result<Vec<ChartItem>, ExtensionError> {
        let cfg: DoubanConfig = config_or_default();
        charts::get_chart(&cfg, &id, limit)
    }
}

impl cue_extension_sdk::ScheduledTaskGuest for DoubanExtension {
    fn schedule() -> Result<Option<String>, ExtensionError> {
        let cfg: DoubanConfig = config_or_default();
        let cron = cfg.wish_sync_cron.trim();
        if !cfg.wish_sync_enabled || cron.is_empty() {
            return Ok(None);
        }
        if cron.split_whitespace().count() != 5 {
            return Err(cue_extension_sdk::prelude::err(
                cue_extension_sdk::prelude::ErrorCode::InvalidArg,
                t!("wishlist.cron"),
            ));
        }
        Ok(Some(cron.to_owned()))
    }

    fn run() -> Result<String, ExtensionError> {
        wish_sync::sync_all(&config_or_default())
    }
}

export_extension!(DoubanExtension);

#[cfg(test)]
mod tests {
    use cue_extension_sdk::prelude::{ErrorCode, MediaKind, err};

    use crate::{
        client::is_cookie_allowed_url,
        config::{
            UserMapping, WishSyncActions, WishSyncInitialMode, is_valid_douban_uid,
            parse_user_mappings,
        },
        protocol::{
            extract_subject_id, normalize_abstract_title, parse_duration_seconds,
            strip_pubdate_region,
        },
        scraper::build_rating,
        wish_sync::{
            UserSyncState, WishEntry, WishFetchOutcome, apply_wishlist_to_user,
            group_mappings_by_uid, state_kv_key,
        },
    };

    #[test]
    fn cookie_scope_restricted_to_douban_https_hosts() {
        assert!(!is_cookie_allowed_url(&crate::protocol::h5_url("1292052")));
        assert!(is_cookie_allowed_url(
            "https://m.douban.com/rexxar/api/v2/subject/1292052"
        ));
        assert!(is_cookie_allowed_url(
            "https://movie.douban.com/j/subject_abstract"
        ));
        assert!(!is_cookie_allowed_url(
            "http://m.douban.com/rexxar/api/v2/subject/1292052"
        ));
        assert!(!is_cookie_allowed_url(
            "https://img1.doubanio.com/view/photo/l/public/p1.jpg"
        ));
        assert!(!is_cookie_allowed_url(
            "https://evil.example.com/m.douban.com/"
        ));
    }

    #[test]
    fn user_mapping_textarea_parsing_and_uid_validation() {
        let raw = r#"
            # comment line
            1=12345678
            2 : 87654321  # inline comment
            3, 12345678
            4 custom_uid_01
            bad=123
            0=999
            5=../etc/passwd
            6=foo/bar
            1=12345678
        "#;
        let parsed = parse_user_mappings(raw);
        assert_eq!(
            parsed,
            vec![
                UserMapping {
                    cue_user_id: 1,
                    douban_uid: "12345678".to_owned()
                },
                UserMapping {
                    cue_user_id: 2,
                    douban_uid: "87654321".to_owned()
                },
                UserMapping {
                    cue_user_id: 3,
                    douban_uid: "12345678".to_owned()
                },
                UserMapping {
                    cue_user_id: 4,
                    douban_uid: "custom_uid_01".to_owned()
                },
            ]
        );
        let grouped = group_mappings_by_uid(&parsed);
        assert_eq!(grouped.get("12345678"), Some(&vec![1, 3]));
        assert!(!is_valid_douban_uid(""));
        assert!(!is_valid_douban_uid("../secret"));
        assert!(!is_valid_douban_uid("a/b"));
    }

    #[test]
    fn protocol_parsers_handle_douban_edge_cases() {
        assert_eq!(extract_subject_id("1292052").as_deref(), Some("1292052"));
        assert_eq!(
            extract_subject_id("https://movie.douban.com/subject/26647087/").as_deref(),
            Some("26647087")
        );
        assert_eq!(parse_duration_seconds("45分钟"), Some(45 * 60));
        assert_eq!(parse_duration_seconds("142 min"), Some(142 * 60));
        assert_eq!(parse_duration_seconds("unknown"), None);
        assert_eq!(strip_pubdate_region("2023-01-15(中国大陆)"), "2023-01-15");
        assert_eq!(
            normalize_abstract_title("\u{200E}三体 (2023)", Some(2023)),
            "三体"
        );
        // Zero or out-of-range ratings are rejected.
        assert!(build_rating(Some(0.0), Some(10.0), Some(100)).is_none());
        assert!(build_rating(Some(11.0), Some(10.0), Some(100)).is_none());
        let valid = build_rating(Some(8.7), None, Some(543071)).expect("valid rating");
        assert_eq!(valid.max_value, Some(10.0));
        assert_eq!(valid.vote_count, Some(543071));
    }

    #[test]
    fn wishlist_baseline_dedup_and_partial_retry_isolation() {
        let page1 = WishFetchOutcome {
            entries: vec![WishEntry {
                sid: "1292052".to_owned(),
                kind: MediaKind::Movie,
            }],
            complete: false,
            unrecognized_count: 0,
        };
        let mut state = UserSyncState::default();

        // Incomplete first run in BaselineOnly mode must NOT mark baseline complete.
        let s1 = apply_wishlist_to_user(
            1,
            &page1,
            WishSyncInitialMode::BaselineOnly,
            WishSyncActions::FollowAndRequest,
            &mut state,
            |_, _, _| panic!("must not call follow during baseline"),
            |_, _, _| panic!("must not call request during baseline"),
            |_, _| Ok(()),
        );
        assert_eq!(s1.follows_succeeded, 0);
        assert!(!state.baseline_complete);

        // Complete baseline run marks baseline_complete = true without firing actions.
        let full_baseline = WishFetchOutcome {
            entries: vec![WishEntry {
                sid: "1292052".to_owned(),
                kind: MediaKind::Movie,
            }],
            complete: true,
            unrecognized_count: 0,
        };
        apply_wishlist_to_user(
            1,
            &full_baseline,
            WishSyncInitialMode::BaselineOnly,
            WishSyncActions::FollowAndRequest,
            &mut state,
            |_, _, _| panic!("must not call follow during baseline"),
            |_, _, _| panic!("must not call request during baseline"),
            |_, _| Ok(()),
        );
        assert!(state.baseline_complete);

        // Next run adds a new TV show; simulate follow succeeding and request failing.
        let next_run = WishFetchOutcome {
            entries: vec![
                WishEntry {
                    sid: "1292052".to_owned(),
                    kind: MediaKind::Movie,
                },
                WishEntry {
                    sid: "26647087".to_owned(),
                    kind: MediaKind::Tv,
                },
            ],
            complete: true,
            unrecognized_count: 0,
        };
        let mut follow_calls = Vec::new();
        let mut request_calls = Vec::new();
        let s2 = apply_wishlist_to_user(
            1,
            &next_run,
            WishSyncInitialMode::BaselineOnly,
            WishSyncActions::FollowAndRequest,
            &mut state,
            |_, _, sid| {
                follow_calls.push(sid.to_owned());
                Ok(())
            },
            |_, _, sid| {
                request_calls.push(sid.to_owned());
                Err(err(ErrorCode::Network, "simulated request failure"))
            },
            |_, _| Ok(()),
        );
        assert_eq!(follow_calls, vec!["26647087"]);
        assert_eq!(request_calls, vec!["26647087"]);
        assert_eq!(s2.follows_succeeded, 1);
        assert_eq!(s2.requests_succeeded, 0);
        assert_eq!(s2.action_failures, 1);

        // Retry run must only retry the failed request, never duplicate follow or baseline items.
        follow_calls.clear();
        request_calls.clear();
        let s3 = apply_wishlist_to_user(
            1,
            &next_run,
            WishSyncInitialMode::BaselineOnly,
            WishSyncActions::FollowAndRequest,
            &mut state,
            |_, _, sid| {
                follow_calls.push(sid.to_owned());
                Ok(())
            },
            |_, _, sid| {
                request_calls.push(sid.to_owned());
                Ok(())
            },
            |_, _| Ok(()),
        );
        assert!(follow_calls.is_empty());
        assert_eq!(request_calls, vec!["26647087"]);
        assert_eq!(s3.requests_succeeded, 1);
        assert_eq!(s3.action_failures, 0);

        // Mapping change uses a distinct KV key.
        assert_ne!(state_kv_key(1, "12345678"), state_kv_key(1, "87654321"));
    }
}
