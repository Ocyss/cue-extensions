use cue_extension_sdk::{
    AirSchedule, CustomField, CustomFieldKind, ExtensionGuest, ScrapeQuery, ScrapedEpisode,
    ArtworkKind, ScrapedArtwork, ScrapedMedia, ScrapedRating, ScrapedSeason, ScraperGuest, SearchHit, SeriesStatus,
    export_extension,
    prelude::{
        ExtensionError, ExternalId, HttpClient, MediaKind, config_or_default, err_invalid, host,
        language_chain, non_empty_str, normalize_date, parse_year, score_title_year,
        today_iso_utc, weekday_from_date,
    },
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
struct BangumiConfig {
    #[serde(default)]
    access_token: String,
    #[serde(default = "default_ua")]
    user_agent: String,
    #[serde(default = "default_base_url")]
    base_url: String,
}

fn default_ua() -> String {
    "CueMediaServer/0.1 (https://github.com/Ocyss/cue)".to_owned()
}
fn default_base_url() -> String {
    "https://api.bgm.tv".to_owned()
}

impl Default for BangumiConfig {
    fn default() -> Self {
        Self {
            access_token: String::new(),
            user_agent: default_ua(),
            base_url: default_base_url(),
        }
    }
}

impl BangumiConfig {
    fn effective_base_url(&self) -> &str {
        let s = self.base_url.trim().trim_end_matches('/');
        if s.is_empty() { "https://api.bgm.tv" } else { s }
    }

    fn effective_ua(&self) -> &str {
        let s = self.user_agent.trim();
        if s.is_empty() {
            "CueMediaServer/0.1"
        } else {
            s
        }
    }

    fn build_client(&self) -> HttpClient {
        let mut b = HttpClient::builder()
            .base_url(self.effective_base_url())
            .default_header("Accept", "application/json")
            .default_header("User-Agent", self.effective_ua())
            .default_timeout_ms(15_000);
        let tok = self.access_token.trim();
        if !tok.is_empty() {
            b = b.default_header("Authorization", format!("Bearer {tok}"));
        }
        b.build()
    }
}

fn bgm_get<T: serde::de::DeserializeOwned>(
    cfg: &BangumiConfig,
    path: &str,
    params: &[(&str, String)],
) -> Result<T, ExtensionError> {
    let client = cfg.build_client();
    let mut req = client.get(path);
    if !params.is_empty() {
        req = req.query(params);
    }
    req.send_checked_json("Bangumi")
}

fn bgm_post<B: Serialize, T: serde::de::DeserializeOwned>(
    cfg: &BangumiConfig,
    path: &str,
    params: &[(&str, String)],
    body: &B,
) -> Result<T, ExtensionError> {
    let client = cfg.build_client();
    let mut req = client.post(path).json(body);
    if !params.is_empty() {
        req = req.query(params);
    }
    req.send_checked_json("Bangumi")
}

// ---------------------------------------------------------------------------
// Upstream Bangumi v0 wire-protocol tokens
// ---------------------------------------------------------------------------

/// Bangumi v0 `/v0/subjects/{id}` does not expose numeric enums for `platform`
/// or broadcast weekday; both are returned as raw wiki strings in Chinese/Japanese.
/// All upstream protocol literals are isolated in this module.
mod bgm_protocol {
    use cue_extension_sdk::prelude::MediaKind;

    pub const STUDIO_KEYS: &[&str] = &["动画制作", "制作", "出品"];
    pub const BROADCAST_DAY_KEYS: &[&str] = &["放送星期"];

    const MOVIE_PLATFORMS: &[&str] = &["剧场版", "movie"];
    const TV_PLATFORMS: &[&str] = &["TV", "WEB", "OVA", "日剧", "欧美剧", "华语剧"];

    /// ISO-8601 weekday (1 = Monday .. 7 = Sunday) mapped from Bangumi wiki tokens.
    const WEEKDAY_PATTERNS: &[(u8, &[&str])] = &[
        (1, &["星期一", "周一", "月曜", "monday", "mon"]),
        (2, &["星期二", "周二", "火曜", "tuesday", "tue"]),
        (3, &["星期三", "周三", "水曜", "wednesday", "wed"]),
        (4, &["星期四", "周四", "木曜", "thursday", "thu"]),
        (5, &["星期五", "周五", "金曜", "friday", "fri"]),
        (6, &["星期六", "周六", "土曜", "saturday", "sat"]),
        (7, &["星期日", "星期天", "周日", "日曜", "sunday", "sun"]),
    ];

    pub fn classify_platform(raw: &str) -> Option<MediaKind> {
        let p = raw.trim();
        if MOVIE_PLATFORMS.iter().any(|m| p.eq_ignore_ascii_case(m)) {
            return Some(MediaKind::Movie);
        }
        if TV_PLATFORMS.iter().any(|t| p.eq_ignore_ascii_case(t)) {
            return Some(MediaKind::Tv);
        }
        None
    }

    pub fn parse_weekday(raw: &str) -> Option<u8> {
        let lower = raw.trim().to_ascii_lowercase();
        WEEKDAY_PATTERNS
            .iter()
            .find_map(|&(iso, tokens)| tokens.iter().any(|t| lower.contains(t)).then_some(iso))
    }
}

// ---------------------------------------------------------------------------
// DTOs
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct SearchSubjectsReq<'a> {
    keyword: &'a str,
    filter: SearchFilter,
}

#[derive(Serialize)]
struct SearchFilter {
    #[serde(rename = "type")]
    subject_types: Vec<u32>,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct PagedResp<T> {
    #[serde(default)]
    data: Vec<T>,
}

#[derive(Deserialize)]
struct BgmImages {
    large: Option<String>,
    common: Option<String>,
    medium: Option<String>,
}

#[derive(Deserialize)]
struct BgmRating {
    rank: Option<u32>,
    total: Option<i64>,
    score: Option<f64>,
}

#[derive(Deserialize)]
struct BgmTag {
    name: String,
}

#[derive(Deserialize)]
struct BgmInfoboxItem {
    key: String,
    value: serde_json::Value,
}

#[derive(Deserialize)]
struct BgmSubject {
    id: u64,
    #[serde(rename = "type", default)]
    subject_type: u32,
    #[serde(default)]
    name: String,
    #[serde(default)]
    name_cn: String,
    #[serde(default)]
    summary: String,
    date: Option<String>,
    platform: Option<String>,
    #[serde(default)]
    eps: u32,
    #[serde(default)]
    total_episodes: u32,
    images: Option<BgmImages>,
    rating: Option<BgmRating>,
    #[serde(default)]
    tags: Vec<BgmTag>,
    #[serde(default)]
    infobox: Vec<BgmInfoboxItem>,
}

#[derive(Deserialize)]
struct BgmEpisode {
    #[serde(default)]
    ep: Option<f64>,
    #[serde(default)]
    sort: f64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    name_cn: String,
    #[serde(default)]
    desc: String,
    airdate: Option<String>,
    duration_seconds: Option<i64>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Decides whether the requested language chain prefers the original title (`name`)
/// over the Chinese localized title (`name_cn`).
fn prefer_original_title(languages: &[String]) -> bool {
    for raw in languages {
        let t = raw.trim();
        if t.eq_ignore_ascii_case("original") {
            return true;
        }
        if let Some(loc) = host::resolve_locale(t) {
            if loc.iso639_1.as_deref() == Some("zh") {
                return false;
            }
            if loc.iso639_1.as_deref() == Some("ja") {
                return true;
            }
        }
    }
    false
}

fn pick_bgm_title(name_cn: &str, name: &str, prefer_original: bool) -> Option<String> {
    if prefer_original {
        non_empty_str(name).or_else(|| non_empty_str(name_cn))
    } else {
        non_empty_str(name_cn).or_else(|| non_empty_str(name))
    }
}

/// Derive the dominant broadcast weekday from episode air dates (or premiere date fallback)
/// using the host's `jiff`-backed date parser.
fn derive_weekday_from_dates(eps: &[ScrapedEpisode], premiered: Option<&str>) -> Option<u8> {
    let mut counts = [0u32; 8];
    for ep in eps {
        if let Some(wd) = ep.premiered.as_deref().and_then(weekday_from_date)
            && (1..=7).contains(&wd)
        {
            counts[wd as usize] += 1;
        }
    }
    if let Some((wd, &cnt)) = counts.iter().enumerate().skip(1).max_by_key(|&(_, c)| c)
        && cnt > 0
    {
        return Some(wd as u8);
    }
    premiered.and_then(weekday_from_date)
}

fn parse_bgm_id(raw: &str) -> Option<u64> {
    raw.trim()
        .trim_start_matches("bangumi:")
        .trim_start_matches("bgm:")
        .parse::<u64>()
        .ok()
}

fn infobox_value_str(items: &[BgmInfoboxItem], keys: &[&str]) -> Option<String> {
    for item in items {
        if keys.iter().any(|k| item.key.trim() == *k) {
            match &item.value {
                serde_json::Value::String(s) if !s.trim().is_empty() => {
                    return Some(s.trim().to_owned());
                }
                serde_json::Value::Array(arr) => {
                    let parts: Vec<String> = arr
                        .iter()
                        .filter_map(|v| {
                            v.get("v")
                                .and_then(|x| x.as_str())
                                .or_else(|| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToOwned::to_owned)
                        })
                        .collect();
                    if !parts.is_empty() {
                        return Some(parts.join(", "));
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn subject_kind(subj: &BgmSubject, fallback: MediaKind) -> MediaKind {
    if let Some(kind) = subj
        .platform
        .as_deref()
        .and_then(bgm_protocol::classify_platform)
    {
        return kind;
    }
    if subj.total_episodes > 1 || subj.eps > 1 {
        return MediaKind::Tv;
    }
    fallback
}

fn fetch_subject_episodes(
    cfg: &BangumiConfig,
    subject_id: u64,
    season_number: i32,
    prefer_original: bool,
) -> Vec<ScrapedEpisode> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    for _ in 0..5 {
        let params = [
            ("subject_id", subject_id.to_string()),
            ("type", "0".to_owned()),
            ("limit", "100".to_owned()),
            ("offset", offset.to_string()),
        ];
        let Ok(page) = bgm_get::<PagedResp<BgmEpisode>>(cfg, "/v0/episodes", &params) else {
            break;
        };
        let count = page.data.len();
        for (idx, ep) in page.data.into_iter().enumerate() {
            let ep_num = ep
                .ep
                .filter(|&v| v > 0.0)
                .map(|v| v.round() as i32)
                .or_else(|| (ep.sort > 0.0).then_some(ep.sort.round() as i32))
                .unwrap_or((offset + idx + 1) as i32);
            let abs_num = (ep.sort > 0.0).then_some(ep.sort.round() as i32);
            let title = pick_bgm_title(&ep.name_cn, &ep.name, prefer_original)
                .unwrap_or_else(|| format!("Episode {ep_num}"));
            out.push(ScrapedEpisode {
                season_number,
                episode_number: ep_num,
                absolute_number: abs_num,
                title,
                plot: non_empty_str(&ep.desc),
                premiered: ep.airdate.as_deref().and_then(normalize_date),
                runtime_seconds: ep.duration_seconds.filter(|&s| s > 0),
                rating: None,
                still_url: None,
                still_fetch_auth: None,
                custom_fields: Vec::new(),
                linked_movie_ids: Vec::new(),
                airs_before_season: None,
                airs_before_episode: None,
                airs_after_season: None,
            });
        }
        if count < 100 {
            break;
        }
        offset += count;
    }
    out.sort_by_key(|e| e.episode_number);
    out
}

fn fetch_subject_detail(
    cfg: &BangumiConfig,
    subject_id: u64,
    fallback_kind: MediaKind,
    season_num: Option<i32>,
    episode_num: Option<i32>,
    languages: &[String],
) -> Result<ScrapedMedia, ExtensionError> {
    let subj: BgmSubject = bgm_get(cfg, &format!("/v0/subjects/{subject_id}"), &[])?;
    let kind = subject_kind(&subj, fallback_kind);
    let sn = season_num.unwrap_or(1);
    let prefer_orig = prefer_original_title(languages);

    let title = pick_bgm_title(&subj.name_cn, &subj.name, prefer_orig)
        .unwrap_or_else(|| format!("Bangumi {subject_id}"));
    let original_title = non_empty_str(&subj.name);
    let premiered = subj.date.as_deref().and_then(normalize_date);
    let release_year = premiered
        .as_deref()
        .and_then(parse_year)
        .or_else(|| subj.date.as_deref().and_then(parse_year));

    let poster_url = subj.images.as_ref().and_then(|imgs| {
        imgs.large
            .clone()
            .or_else(|| imgs.common.clone())
            .or_else(|| imgs.medium.clone())
    });

    let mut ratings = Vec::new();
    let mut custom_fields = Vec::new();
    if let Some(r) = &subj.rating {
        if let Some(score) = r.score.filter(|&v| v > 0.0) {
            ratings.push(ScrapedRating {
                provider: "bangumi".to_owned(),
                value: (score * 10.0).round() / 10.0,
                max_value: Some(10.0),
                vote_count: r.total.filter(|&v| v >= 0),
            });
        }
        if let Some(rank) = r.rank.filter(|&rk| rk > 0) {
            custom_fields.push(CustomField {
                key: "bangumi_rank".to_owned(),
                label: None,
                value: format!("#{rank}"),
                kind: Some(CustomFieldKind::Badge),
            });
        }
    }

    if let Some(plat) = subj.platform.as_deref().and_then(non_empty_str) {
        custom_fields.push(CustomField {
            key: "platform".to_owned(),
            label: None,
            value: plat,
            kind: Some(CustomFieldKind::Badge),
        });
    }

    let studio = infobox_value_str(&subj.infobox, bgm_protocol::STUDIO_KEYS);
    if let Some(st) = &studio {
        custom_fields.push(CustomField {
            key: "animation_studio".to_owned(),
            label: None,
            value: st.clone(),
            kind: Some(CustomFieldKind::Text),
        });
    }

    let broadcast_day_wd = infobox_value_str(&subj.infobox, bgm_protocol::BROADCAST_DAY_KEYS)
        .as_deref()
        .and_then(bgm_protocol::parse_weekday);

    let mut genres = Vec::new();
    if subj.subject_type == 2 {
        genres.push("animation".to_owned());
    }
    let tags: Vec<String> = subj
        .tags
        .into_iter()
        .take(8)
        .map(|t| t.name)
        .filter(|s| !s.trim().is_empty())
        .collect();

    let (
        seasons,
        active_season,
        active_episode,
        status,
        total_episodes,
        last_aired,
        next_air,
        air_schedule,
    ) = if kind == MediaKind::Tv {
        let eps = fetch_subject_episodes(cfg, subj.id, sn, prefer_orig);
        let today = today_iso_utc();
        let mut last_a: Option<String> = None;
        let mut next_a: Option<String> = None;
        for e in &eps {
            if let Some(air) = e.premiered.as_deref() {
                if air <= today.as_str() {
                    if last_a.as_deref().is_none_or(|cur| air > cur) {
                        last_a = Some(air.to_owned());
                    }
                } else if next_a.as_deref().is_none_or(|cur| air < cur) {
                    next_a = Some(air.to_owned());
                }
            }
        }
        let total_ep = if subj.total_episodes > 0 {
            Some(subj.total_episodes)
        } else if subj.eps > 0 {
            Some(subj.eps)
        } else if !eps.is_empty() {
            Some(eps.len() as u32)
        } else {
            None
        };
        let derived_status = if next_a.is_some() {
            if last_a.is_some() {
                SeriesStatus::Airing
            } else {
                SeriesStatus::Planned
            }
        } else if last_a.is_some() {
            SeriesStatus::Ended
        } else if premiered.as_deref().is_some_and(|p| p > today.as_str()) {
            SeriesStatus::Planned
        } else {
            SeriesStatus::Unknown
        };

        let weekday =
            broadcast_day_wd.or_else(|| derive_weekday_from_dates(&eps, premiered.as_deref()));
        let sched = weekday.map(|wd| AirSchedule {
            weekdays: vec![wd],
            time: None,
            timezone: Some("Asia/Tokyo".to_owned()),
        });

        let active_ep = episode_num.and_then(|en| {
            eps.iter()
                .find(|e| e.episode_number == en || e.absolute_number == Some(en))
                .cloned()
        });
        let season_obj = ScrapedSeason {
            season_number: sn,
            title: format!("Season {sn}"),
            plot: None,
            premiered: premiered.clone(),
            expected_episode_count: total_ep,
            poster_url: poster_url.clone(),
            poster_fetch_auth: None,
            episodes: eps,
            custom_fields: Vec::new(),
        };
        (
            vec![season_obj.clone()],
            Some(season_obj),
            active_ep,
            Some(derived_status),
            total_ep,
            last_a,
            next_a,
            sched,
        )
    } else {
        (Vec::new(), None, None, None, None, None, None, None)
    };

    Ok(ScrapedMedia {
        kind,
        primary_external_id: subj.id.to_string(),
        title,
        original_title,
        plot: non_empty_str(&subj.summary),
        outline: None,
        tagline: None,
        release_year,
        premiered,
        runtime_seconds: None,
        content_rating: None,
        genres,
        tags,
        countries: Vec::new(),
        original_language: None,
        studios: studio.into_iter().collect(),
        ratings,
        external_ids: vec![ExternalId {
            namespace: "bangumi".to_owned(),
            value: subj.id.to_string(),
        }],
        credits: Vec::new(),
        poster_url: poster_url.clone(),
        backdrop_url: None,
        logo_url: None,
        artworks: poster_url
            .into_iter()
            .map(|url| ScrapedArtwork {
                kind: ArtworkKind::Poster,
                url,
                width: None,
                height: None,
                language: None,
                score: None,
                fetch_auth: None,
            })
            .collect(),
        status,
        total_seasons: (kind == MediaKind::Tv).then_some(1),
        total_episodes,
        last_aired_date: last_aired,
        next_air_date: next_air,
        air_schedule,
        seasons,
        season: active_season,
        episode: active_episode,
        custom_fields,
    })
}

struct BangumiScraper;

impl ExtensionGuest for BangumiScraper {
    fn health() -> Result<String, ExtensionError> {
        let cfg: BangumiConfig = config_or_default();
        let _subj: BgmSubject = bgm_get(&cfg, "/v0/subjects/1", &[])?;
        Ok("ok (Bangumi v0 API reachable)".to_owned())
    }
}

impl ScraperGuest for BangumiScraper {
    fn search(query: ScrapeQuery, limit: u32) -> Result<Vec<SearchHit>, ExtensionError> {
        let cfg: BangumiConfig = config_or_default();
        let keyword = query.title.trim();
        if keyword.is_empty() {
            return Ok(Vec::new());
        }
        let chain = language_chain(&query.languages, "zh-CN");
        let prefer_orig = prefer_original_title(&chain);
        let max_items = limit.clamp(1, 20);
        // Type 2 = Anime, Type 6 = Real (Live-action TV/Movie)
        let req = SearchSubjectsReq {
            keyword,
            filter: SearchFilter {
                subject_types: vec![2, 6],
            },
        };
        let resp: PagedResp<BgmSubject> = bgm_post(
            &cfg,
            "/v0/search/subjects",
            &[("limit", max_items.to_string())],
            &req,
        )?;
        let mut hits = Vec::new();
        for subj in resp.data {
            let year = subj.date.as_deref().and_then(parse_year);
            let title = pick_bgm_title(&subj.name_cn, &subj.name, prefer_orig)
                .unwrap_or_else(|| subj.id.to_string());
            let original_title = non_empty_str(&subj.name);
            let score = score_title_year(
                keyword,
                query.year,
                &title,
                original_title.as_deref(),
                year,
            );
            let kind = subject_kind(&subj, query.kind);
            hits.push(SearchHit {
                external_id: subj.id.to_string(),
                kind,
                title,
                original_title,
                release_year: year,
                poster_url: subj.images.as_ref().and_then(|i| {
                    i.common
                        .clone()
                        .or_else(|| i.large.clone())
                        .or_else(|| i.medium.clone())
                }),
                score,
            });
        }
        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        Ok(hits)
    }

    fn get_details(
        external_id: String,
        kind: MediaKind,
        season: Option<i32>,
        episode: Option<i32>,
        languages: Vec<String>,
    ) -> Result<ScrapedMedia, ExtensionError> {
        let cfg: BangumiConfig = config_or_default();
        let id = parse_bgm_id(&external_id)
            .ok_or_else(|| err_invalid(format!("Invalid Bangumi ID: {external_id}")))?;
        let chain = language_chain(&languages, "zh-CN");
        fetch_subject_detail(&cfg, id, kind, season, episode, &chain)
    }

    fn get_season_episodes(
        external_id: String,
        season_number: i32,
        languages: Vec<String>,
    ) -> Result<ScrapedSeason, ExtensionError> {
        let cfg: BangumiConfig = config_or_default();
        let id = parse_bgm_id(&external_id)
            .ok_or_else(|| err_invalid(format!("Invalid Bangumi ID: {external_id}")))?;
        let chain = language_chain(&languages, "zh-CN");
        let eps = fetch_subject_episodes(&cfg, id, season_number, prefer_original_title(&chain));
        let count = eps.len() as u32;
        Ok(ScrapedSeason {
            season_number,
            title: format!("Season {season_number}"),
            plot: None,
            premiered: eps.first().and_then(|e| e.premiered.clone()),
            expected_episode_count: Some(count),
            poster_url: None,
            poster_fetch_auth: None,
            episodes: eps,
            custom_fields: Vec::new(),
        })
    }

    fn scrape(query: ScrapeQuery) -> Result<Option<ScrapedMedia>, ExtensionError> {
        let cfg: BangumiConfig = config_or_default();
        let chain = language_chain(&query.languages, "zh-CN");
        // 1. Direct Bangumi ID
        for ext in &query.external_ids {
            if (ext.namespace.eq_ignore_ascii_case("bangumi")
                || ext.namespace.eq_ignore_ascii_case("bgm"))
                && let Some(id) = parse_bgm_id(&ext.value)
            {
                return fetch_subject_detail(
                    &cfg,
                    id,
                    query.kind,
                    query.season,
                    query.episode,
                    &chain,
                )
                .map(Some);
            }
        }
        // 2. Search by title (+ scored ranking against year)
        let hits = Self::search(query.clone(), 8)?;
        if let Some(hit) = hits.first()
            && let Some(id) = parse_bgm_id(&hit.external_id)
        {
            return fetch_subject_detail(&cfg, id, hit.kind, query.season, query.episode, &chain)
                .map(Some);
        }
        Ok(None)
    }
}

export_extension!(BangumiScraper);
