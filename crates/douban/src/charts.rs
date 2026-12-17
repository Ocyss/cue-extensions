use std::collections::HashSet;

use cue_extension_sdk::{
    Chart, ChartItem, t,
    prelude::{ErrorCode, ExtensionError, ExternalId, MediaKind, err, err_invalid},
};
use serde::Deserialize;

use crate::{
    client::{StringOrInt, get_rexxar_json},
    config::DoubanConfig,
    protocol::{
        CAT_HIDDEN_GEM, CAT_TOP_RATED, DESKTOP_HOST, FILTER_ALL, MOBILE_HOST, extract_subject_id,
    },
    scraper::parse_media_kind,
};

const MAX_CHART_PAGES: usize = 25;

#[derive(Debug, Clone, Copy)]
enum ChartSource {
    Collection {
        key: &'static str,
        page_size: usize,
        default_kind: Option<MediaKind>,
    },
    RecentHot {
        kind_path: &'static str,
        category: &'static str,
        filter: &'static str,
        default_kind: MediaKind,
    },
}

struct ChartDef {
    id: &'static str,
    i18n_key: &'static str,
    supported_kinds: &'static [MediaKind],
    source: ChartSource,
}

const CHARTS: &[ChartDef] = &[
    // 4.1 Fixed subject_collection charts
    ChartDef {
        id: "movie_top250",
        i18n_key: "movie_top250",
        supported_kinds: &[MediaKind::Movie],
        source: ChartSource::Collection {
            key: "movie_top250",
            page_size: 25,
            default_kind: Some(MediaKind::Movie),
        },
    },
    ChartDef {
        id: "movie_weekly_best",
        i18n_key: "movie_weekly_best",
        supported_kinds: &[MediaKind::Movie],
        source: ChartSource::Collection {
            key: "movie_weekly_best",
            page_size: 10,
            default_kind: Some(MediaKind::Movie),
        },
    },
    ChartDef {
        id: "movie_real_time_hotest",
        i18n_key: "movie_real_time_hotest",
        supported_kinds: &[MediaKind::Movie],
        source: ChartSource::Collection {
            key: "movie_real_time_hotest",
            page_size: 20,
            default_kind: Some(MediaKind::Movie),
        },
    },
    ChartDef {
        id: "movie_hot_gaia",
        i18n_key: "movie_hot_gaia",
        supported_kinds: &[MediaKind::Movie],
        source: ChartSource::Collection {
            key: "movie_hot_gaia",
            page_size: 20,
            default_kind: Some(MediaKind::Movie),
        },
    },
    ChartDef {
        id: "movie_showing",
        i18n_key: "movie_showing",
        supported_kinds: &[MediaKind::Movie],
        source: ChartSource::Collection {
            key: "movie_showing",
            page_size: 20,
            default_kind: Some(MediaKind::Movie),
        },
    },
    ChartDef {
        id: "tv_chinese_best_weekly",
        i18n_key: "tv_chinese_best_weekly",
        supported_kinds: &[MediaKind::Tv],
        source: ChartSource::Collection {
            key: "tv_chinese_best_weekly",
            page_size: 10,
            default_kind: Some(MediaKind::Tv),
        },
    },
    ChartDef {
        id: "tv_global_best_weekly",
        i18n_key: "tv_global_best_weekly",
        supported_kinds: &[MediaKind::Tv],
        source: ChartSource::Collection {
            key: "tv_global_best_weekly",
            page_size: 10,
            default_kind: Some(MediaKind::Tv),
        },
    },
    ChartDef {
        id: "tv_real_time_hotest",
        i18n_key: "tv_real_time_hotest",
        supported_kinds: &[MediaKind::Tv],
        source: ChartSource::Collection {
            key: "tv_real_time_hotest",
            page_size: 20,
            default_kind: Some(MediaKind::Tv),
        },
    },
    ChartDef {
        id: "tv_hot",
        i18n_key: "tv_hot",
        supported_kinds: &[MediaKind::Tv],
        source: ChartSource::Collection {
            key: "tv_hot",
            page_size: 20,
            default_kind: Some(MediaKind::Tv),
        },
    },
    ChartDef {
        id: "tv_animation",
        i18n_key: "tv_animation",
        supported_kinds: &[MediaKind::Tv],
        source: ChartSource::Collection {
            key: "tv_animation",
            page_size: 20,
            default_kind: Some(MediaKind::Tv),
        },
    },
    ChartDef {
        id: "show_chinese_best_weekly",
        i18n_key: "show_chinese_best_weekly",
        supported_kinds: &[MediaKind::Tv],
        source: ChartSource::Collection {
            key: "show_chinese_best_weekly",
            page_size: 10,
            default_kind: Some(MediaKind::Tv),
        },
    },
    ChartDef {
        id: "show_global_best_weekly",
        i18n_key: "show_global_best_weekly",
        supported_kinds: &[MediaKind::Tv],
        source: ChartSource::Collection {
            key: "show_global_best_weekly",
            page_size: 10,
            default_kind: Some(MediaKind::Tv),
        },
    },
    ChartDef {
        id: "show_hot",
        i18n_key: "show_hot",
        supported_kinds: &[MediaKind::Tv],
        source: ChartSource::Collection {
            key: "show_hot",
            page_size: 20,
            default_kind: Some(MediaKind::Tv),
        },
    },
    ChartDef {
        id: "subject_real_time_hotest",
        i18n_key: "subject_real_time_hotest",
        supported_kinds: &[MediaKind::Movie, MediaKind::Tv],
        source: ChartSource::Collection {
            key: "subject_real_time_hotest",
            page_size: 20,
            default_kind: None,
        },
    },
    // 4.2 Category recent_hot charts
    ChartDef {
        id: "recent_hot:movie:top_rated:all",
        i18n_key: "recent_hot_movie_top_rated",
        supported_kinds: &[MediaKind::Movie],
        source: ChartSource::RecentHot {
            kind_path: "movie",
            category: CAT_TOP_RATED,
            filter: FILTER_ALL,
            default_kind: MediaKind::Movie,
        },
    },
    ChartDef {
        id: "recent_hot:movie:hidden_gem:all",
        i18n_key: "recent_hot_movie_hidden_gem",
        supported_kinds: &[MediaKind::Movie],
        source: ChartSource::RecentHot {
            kind_path: "movie",
            category: CAT_HIDDEN_GEM,
            filter: FILTER_ALL,
            default_kind: MediaKind::Movie,
        },
    },
    ChartDef {
        id: "recent_hot:tv:tv:tv_domestic",
        i18n_key: "recent_hot_tv_domestic",
        supported_kinds: &[MediaKind::Tv],
        source: ChartSource::RecentHot {
            kind_path: "tv",
            category: "tv",
            filter: "tv_domestic",
            default_kind: MediaKind::Tv,
        },
    },
    ChartDef {
        id: "recent_hot:tv:tv:tv_american",
        i18n_key: "recent_hot_tv_american",
        supported_kinds: &[MediaKind::Tv],
        source: ChartSource::RecentHot {
            kind_path: "tv",
            category: "tv",
            filter: "tv_american",
            default_kind: MediaKind::Tv,
        },
    },
    ChartDef {
        id: "recent_hot:tv:tv:tv_japanese",
        i18n_key: "recent_hot_tv_japanese",
        supported_kinds: &[MediaKind::Tv],
        source: ChartSource::RecentHot {
            kind_path: "tv",
            category: "tv",
            filter: "tv_japanese",
            default_kind: MediaKind::Tv,
        },
    },
    ChartDef {
        id: "recent_hot:tv:tv:tv_korean",
        i18n_key: "recent_hot_tv_korean",
        supported_kinds: &[MediaKind::Tv],
        source: ChartSource::RecentHot {
            kind_path: "tv",
            category: "tv",
            filter: "tv_korean",
            default_kind: MediaKind::Tv,
        },
    },
    ChartDef {
        id: "recent_hot:tv:tv:tv_documentary",
        i18n_key: "recent_hot_tv_documentary",
        supported_kinds: &[MediaKind::Tv],
        source: ChartSource::RecentHot {
            kind_path: "tv",
            category: "tv",
            filter: "tv_documentary",
            default_kind: MediaKind::Tv,
        },
    },
];

#[derive(Debug, Deserialize)]
struct CollectionItemsResponse {
    #[serde(default)]
    total: Option<usize>,
    #[serde(default)]
    subject_collection_items: Vec<ListSubjectItem>,
}

#[derive(Debug, Deserialize)]
struct RecentHotResponse {
    #[serde(default)]
    total: Option<usize>,
    #[serde(default)]
    items: Vec<ListSubjectItem>,
}

#[derive(Debug, Deserialize)]
struct ListSubjectItem {
    #[serde(default)]
    id: Option<StringOrInt>,
    #[serde(rename = "type", default)]
    kind: Option<String>,
}

pub fn list_charts() -> Vec<Chart> {
    CHARTS
        .iter()
        .map(|def| Chart {
            id: def.id.to_owned(),
            title: t!(&format!("charts.{}.title", def.i18n_key)),
            description: Some(t!(&format!("charts.{}.description", def.i18n_key))),
            supported_kinds: def.supported_kinds.to_vec(),
            provides_external_ids: vec!["douban".to_owned()],
        })
        .collect()
}

pub fn get_chart(
    cfg: &DoubanConfig,
    id: &str,
    limit: u32,
) -> Result<Vec<ChartItem>, ExtensionError> {
    let def = CHARTS
        .iter()
        .find(|c| c.id == id)
        .ok_or_else(|| err_invalid(format!("Unknown Douban chart: {id}")))?;

    let target_limit = limit as usize;
    if target_limit == 0 {
        return Ok(Vec::new());
    }

    match def.source {
        ChartSource::Collection {
            key,
            page_size,
            default_kind,
        } => fetch_collection_chart(cfg, key, page_size, default_kind, target_limit),
        ChartSource::RecentHot {
            kind_path,
            category,
            filter,
            default_kind,
        } => fetch_recent_hot_chart(cfg, kind_path, category, filter, default_kind, target_limit),
    }
}

fn fetch_collection_chart(
    cfg: &DoubanConfig,
    key: &str,
    page_size: usize,
    default_kind: Option<MediaKind>,
    target_limit: usize,
) -> Result<Vec<ChartItem>, ExtensionError> {
    let path = format!("subject_collection/{key}/items");
    let referer = format!("{MOBILE_HOST}/subject_collection/{key}");

    let mut out = Vec::with_capacity(target_limit.min(100));
    let mut seen = HashSet::new();
    let mut start = 0usize;

    for _ in 0..MAX_CHART_PAGES {
        let count = page_size.min(target_limit.saturating_sub(out.len()).max(page_size));
        let params = [
            ("start", start.to_string()),
            ("count", count.to_string()),
        ];
        let resp: CollectionItemsResponse = get_rexxar_json(cfg, &path, &referer, &params)?;
        let raw_len = resp.subject_collection_items.len();

        if raw_len == 0 {
            if let Some(total) = resp.total
                && start < total
                && out.len() < target_limit
            {
                return Err(err(
                    ErrorCode::Network,
                    format!("Douban chart '{key}' returned unexpected empty page at start={start} (total={total})"),
                ));
            }
            break;
        }

        let before = out.len();
        let mut page_had_valid = false;
        for item in resp.subject_collection_items {
            let Some(sid) = item.id.as_ref().and_then(|v| extract_subject_id(&v.0)) else {
                continue;
            };
            let Some(kind) = item
                .kind
                .as_deref()
                .and_then(parse_media_kind)
                .or(default_kind)
            else {
                continue;
            };
            page_had_valid = true;
            if !seen.insert(sid.clone()) {
                continue;
            }
            out.push(ChartItem {
                kind,
                external_ids: vec![ExternalId {
                    namespace: "douban".to_owned(),
                    value: sid,
                }],
            });
            if out.len() >= target_limit {
                return Ok(out);
            }
        }

        // Guard against infinite duplicate page loops when upstream ignores `start`.
        if page_had_valid && out.len() == before {
            return Err(err(
                ErrorCode::Network,
                format!("Douban chart '{key}' returned duplicate page at start={start}"),
            ));
        }

        // Advance strictly by raw upstream item count, not filtered/deduped count.
        start = start.saturating_add(raw_len);
        if let Some(total) = resp.total
            && start >= total
        {
            break;
        }
    }

    Ok(out)
}

fn fetch_recent_hot_chart(
    cfg: &DoubanConfig,
    kind_path: &str,
    category: &str,
    filter: &str,
    default_kind: MediaKind,
    target_limit: usize,
) -> Result<Vec<ChartItem>, ExtensionError> {
    let path = format!("subject/recent_hot/{kind_path}");
    let referer = format!("{DESKTOP_HOST}/{kind_path}");
    let page_size = 20usize;

    let mut out = Vec::with_capacity(target_limit.min(100));
    let mut seen = HashSet::new();
    let mut start = 0usize;

    for _ in 0..MAX_CHART_PAGES {
        let params = [
            ("start", start.to_string()),
            ("limit", page_size.to_string()),
            ("category", category.to_owned()),
            ("type", filter.to_owned()),
        ];
        let resp: RecentHotResponse = get_rexxar_json(cfg, &path, &referer, &params)?;
        let raw_len = resp.items.len();

        if raw_len == 0 {
            if let Some(total) = resp.total
                && start < total
                && out.len() < target_limit
            {
                return Err(err(
                    ErrorCode::Network,
                    format!(
                        "Douban recent_hot '{kind_path}/{filter}' returned unexpected empty page at start={start} (total={total})"
                    ),
                ));
            }
            break;
        }

        let before = out.len();
        let mut page_had_valid = false;
        for item in resp.items {
            let Some(sid) = item.id.as_ref().and_then(|v| extract_subject_id(&v.0)) else {
                continue;
            };
            let kind = item
                .kind
                .as_deref()
                .and_then(parse_media_kind)
                .unwrap_or(default_kind);
            page_had_valid = true;
            if !seen.insert(sid.clone()) {
                continue;
            }
            out.push(ChartItem {
                kind,
                external_ids: vec![ExternalId {
                    namespace: "douban".to_owned(),
                    value: sid,
                }],
            });
            if out.len() >= target_limit {
                return Ok(out);
            }
        }

        if page_had_valid && out.len() == before {
            return Err(err(
                ErrorCode::Network,
                format!("Douban recent_hot '{kind_path}/{filter}' returned duplicate page at start={start}"),
            ));
        }

        start = start.saturating_add(raw_len);
        if let Some(total) = resp.total
            && start >= total
        {
            break;
        }
    }

    Ok(out)
}
