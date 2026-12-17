use std::collections::HashSet;

use cue_extension_sdk::{
    ArtworkKind, CreditRole, CustomField, CustomFieldKind, ScrapeQuery, ScrapedArtwork,
    ScrapedCredit, ScrapedEpisode, ScrapedMedia, ScrapedRating, ScrapedSeason, SearchHit,
    prelude::{
        ArtworkFetchAuth, ErrorCode, ExtensionError, ExternalId, Header, MediaKind, err,
        err_invalid, host, log_warn,
        non_empty, non_empty_str, normalize_date, parse_year, score_title_year, url_encode,
    },
};
use serde::Deserialize;

use crate::{
    client::{StringOrInt, deserialize_opt_f64, deserialize_opt_year, get_json, get_rexxar_json},
    config::DoubanConfig,
    protocol::{
        DESKTOP_HOST, MOBILE_HOST, extract_subject_id, normalize_abstract_title,
        parse_duration_seconds, strip_pubdate_region, subject_web_url,
    },
};

const SEARCH_PAGE_SIZE: usize = 20;
const MAX_SEARCH_PAGES: usize = 3;

// ---------------------------------------------------------------------------
// Wire DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct SearchMovieResponse {
    #[serde(default)]
    total: usize,
    #[serde(default)]
    items: Vec<SearchMovieWrapper>,
    #[serde(default)]
    banned: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SearchMovieWrapper {
    #[serde(default)]
    target_type: Option<String>,
    #[serde(default)]
    target_id: Option<StringOrInt>,
    #[serde(default)]
    target: Option<SearchMovieTarget>,
}

#[derive(Debug, Deserialize)]
struct SearchMovieTarget {
    #[serde(default)]
    id: Option<StringOrInt>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_year")]
    year: Option<i32>,
    #[serde(default)]
    cover_url: Option<String>,
    #[serde(default)]
    pic: Option<DoubanPic>,
}

#[derive(Debug, Deserialize)]
struct DoubanPic {
    #[serde(default)]
    large: Option<String>,
    #[serde(default)]
    normal: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DoubanCover {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    image: Option<DoubanCoverImage>,
}

#[derive(Debug, Deserialize)]
struct DoubanCoverImage {
    #[serde(default)]
    large: Option<DoubanImageAsset>,
    #[serde(default)]
    normal: Option<DoubanImageAsset>,
}

#[derive(Debug, Deserialize)]
struct DoubanImageAsset {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct DoubanRating {
    #[serde(default)]
    value: Option<f64>,
    #[serde(default)]
    max: Option<f64>,
    #[serde(default)]
    count: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
struct DoubanPersonRef {
    id: Option<StringOrInt>,
    #[serde(rename = "type")]
    kind: Option<String>,
    url: Option<String>,
    uri: Option<String>,
    celebrity_id: Option<StringOrInt>,
    personage_id: Option<StringOrInt>,
    latin_name: Option<String>,
    name_en: Option<String>,
    avatar: Option<serde_json::Value>,
    pic: Option<DoubanPic>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    character: Option<String>,
}

impl DoubanPersonRef {
    fn ids(&self) -> Vec<ExternalId> {
        use crate::person::{link_id, valid_id};
        let mut ids = Vec::<ExternalId>::new();
        let mut add = |namespace: &str, value: &str| {
            if !valid_id(value) {
                return false;
            }
            if let Some(id) = ids.iter().find(|id| id.namespace == namespace) {
                return id.value == value;
            }
            ids.push(ExternalId {
                namespace: namespace.into(),
                value: value.into(),
            });
            true
        };
        for (ns, field) in [
            ("douban", &self.celebrity_id),
            ("douban_personage", &self.personage_id),
        ] {
            if let Some(id) = field
                && !id.0.is_empty()
                && !add(ns, &id.0)
            {
                return vec![];
            }
        }
        let typed = match self.kind.as_deref() {
            Some("celebrity") => Some("douban"),
            Some("personage" | "person") => Some("douban_personage"),
            _ => None,
        };
        if let (Some(ns), Some(id)) = (typed, &self.id)
            && !add(ns, &id.0)
        {
            return vec![];
        }
        for url in [&self.url, &self.uri].into_iter().flatten() {
            if let Some((ns, value)) = link_id(url) {
                if !add(ns, value) {
                    return vec![];
                }
                // Rexxar celebrity URIs carry the independent person subject ID.
                if ns == "douban"
                    && url.starts_with("douban://douban.com/celebrity/")
                    && let Some((_, query)) = url.split_once('?')
                {
                    for id in query
                        .split('&')
                        .filter_map(|kv| kv.strip_prefix("subject_id="))
                    {
                        if valid_id(id) && !add("douban_personage", id) {
                            return vec![];
                        }
                    }
                }
            }
        }
        ids
    }
}

#[derive(Deserialize)]
struct CelebrityList {
    #[serde(default)]
    directors: Vec<DoubanPersonRef>,
    #[serde(default)]
    actors: Vec<DoubanPersonRef>,
}

#[derive(Debug, Deserialize)]
struct DoubanTrailer {
    #[serde(default)]
    id: Option<StringOrInt>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    sharing_url: Option<String>,
    #[serde(default)]
    runtime: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct IdentityEvidence {
    imdb_id: Option<String>,
    imdb: Option<String>,
    imdb_url: Option<String>,
    is_series: Option<bool>,
    is_season: Option<bool>,
    season: Option<serde_json::Value>,
    season_number: Option<serde_json::Value>,
    episode_number: Option<serde_json::Value>,
    #[serde(skip)]
    links: Vec<String>,
}

fn imdb_title(value: &str) -> Result<&str, ExtensionError> {
    let value = value.trim();
    let id = if let Some(url) = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
    {
        let path = url
            .strip_prefix("www.")
            .unwrap_or(url)
            .strip_prefix("imdb.com/title/")
            .ok_or_else(|| err_invalid("Invalid IMDb origin"))?;
        let path = path.split(['?', '#']).next().unwrap_or_default();
        path.strip_suffix('/').unwrap_or(path)
    } else {
        value
    };
    if !id.strip_prefix("tt").is_some_and(|n| {
        n.len() >= 7 && n.bytes().all(|b| b.is_ascii_digit()) && !n.trim_matches('0').is_empty()
    }) {
        return Err(err_invalid("Invalid IMDb title ID"));
    }
    Ok(id)
}

#[derive(Debug, Default, Deserialize)]
struct SubjectHeader {
    #[serde(flatten)]
    identity: IdentityEvidence,
    #[serde(default)]
    id: Option<StringOrInt>,
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    subtype: Option<String>,
    #[serde(default)]
    is_tv: Option<bool>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    original_title: Option<String>,
    #[serde(default)]
    aka: Vec<String>,
    episodes_count: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
struct DoubanSubjectDetail {
    #[serde(flatten)]
    header: SubjectHeader,
    #[serde(default)]
    intro: Option<String>,
    #[serde(default)]
    card_subtitle: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_year")]
    year: Option<i32>,
    #[serde(default)]
    pubdate: Vec<String>,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    genres: Vec<String>,
    #[serde(default)]
    countries: Vec<String>,
    #[serde(default)]
    languages: Vec<String>,
    #[serde(default)]
    durations: Vec<String>,
    #[serde(default)]
    directors: Vec<DoubanPersonRef>,
    #[serde(default)]
    actors: Vec<DoubanPersonRef>,

    #[serde(default)]
    episodes_info: Option<String>,
    #[serde(default)]
    rating: Option<DoubanRating>,
    #[serde(default)]
    cover: Option<DoubanCover>,
    #[serde(default)]
    pic: Option<DoubanPic>,
    #[serde(default)]
    cover_url: Option<String>,
    #[serde(default)]
    trailers: Vec<DoubanTrailer>,
}

#[derive(Debug, Deserialize)]
struct ForumTopicsResponse {
    #[serde(default)]
    episode: Option<ForumEpisode>,
}

#[derive(Debug, Deserialize)]
struct ForumEpisode {
    #[serde(default)]
    number: Option<i32>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    broadcast_date: Option<String>,
    #[serde(default)]
    summary: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DesktopSuggestItem {
    #[serde(default)]
    id: Option<StringOrInt>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    sub_title: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_year")]
    year: Option<i32>,
    #[serde(default)]
    img: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DesktopAbstractResponse<T = DesktopAbstractSubject> {
    #[serde(default)]
    r: i64,
    subject: Option<T>,
}

#[derive(Debug, Deserialize)]
struct DesktopAbstractSubject {
    #[serde(flatten)]
    identity: IdentityEvidence,
    #[serde(default)]
    id: Option<StringOrInt>,
    #[serde(default)]
    cover_url: Option<String>,
    #[serde(default)]
    img: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_year")]
    release_year: Option<i32>,
    #[serde(default)]
    is_tv: Option<bool>,
    #[serde(default)]
    subtype: Option<String>,
    #[serde(default)]
    episodes_count: Option<StringOrInt>,
    #[serde(default)]
    region: Option<String>,
    #[serde(default)]
    duration: Option<String>,
    #[serde(default)]
    types: Vec<String>,
    #[serde(default)]
    directors: Vec<String>,
    #[serde(default)]
    actors: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_opt_f64")]
    rate: Option<f64>,
}

// ---------------------------------------------------------------------------
// Public Scraper Entrypoints
// ---------------------------------------------------------------------------

pub fn search_subjects(
    cfg: &DoubanConfig,
    query: &ScrapeQuery,
    limit: u32,
) -> Result<Vec<SearchHit>, ExtensionError> {
    let keyword = query.title.trim();
    if keyword.is_empty() {
        return Ok(Vec::new());
    }
    let max_items = (limit as usize).clamp(1, 50);
    let referer = format!(
        "{MOBILE_HOST}/search/?query={}&type=movie",
        url_encode(keyword)
    );

    let mut hits = Vec::new();
    let mut seen = HashSet::new();
    let mut start = 0usize;

    for page in 0..MAX_SEARCH_PAGES {
        let params = [
            ("q", keyword.to_owned()),
            ("start", start.to_string()),
            ("count", SEARCH_PAGE_SIZE.to_string()),
        ];
        let resp: SearchMovieResponse =
            match get_rexxar_json(cfg, "search/movie", &referer, &params) {
                Ok(r) => r,
                Err(e) => {
                    if page == 0 {
                        if cfg.enable_desktop_fallback
                            && !matches!(e.code, ErrorCode::AuthRequired | ErrorCode::RateLimited)
                        {
                            log_warn(format!(
                                "Douban Rexxar search failed ({}); trying desktop suggest fallback",
                                e.message
                            ));
                            return search_desktop_suggest(
                                cfg, keyword, query.year, query.kind, max_items,
                            );
                        }
                        return Err(e);
                    }
                    log_warn(format!(
                        "Douban search page {} failed ({}); returning partial results",
                        page + 1,
                        e.message
                    ));
                    break;
                }
            };

        if resp.items.is_empty() {
            if page == 0 && resp.banned.as_deref().is_some_and(|b| !b.trim().is_empty()) {
                return Err(err(
                    ErrorCode::RateLimited,
                    "Douban search query is restricted",
                ));
            }
            break;
        }

        let raw_len = resp.items.len();
        for wrapper in resp.items {
            let Some(kind) = wrapper.target_type.as_deref().and_then(parse_media_kind) else {
                continue;
            };
            if kind != query.kind {
                continue;
            }
            let Some(target) = wrapper.target else {
                continue;
            };
            let Some(sid) = target.id.as_ref().and_then(|v| extract_subject_id(&v.0)) else {
                continue;
            };
            if let Some(outer_id) = wrapper
                .target_id
                .as_ref()
                .and_then(|v| extract_subject_id(&v.0))
                && outer_id != sid
            {
                continue;
            }
            let Some(title) = non_empty(target.title) else {
                continue;
            };
            if !seen.insert(sid.clone()) {
                continue;
            }
            let poster_url = non_empty(target.cover_url).or_else(|| {
                target
                    .pic
                    .and_then(|p| non_empty(p.large).or_else(|| non_empty(p.normal)))
            });
            let score = score_title_year(keyword, query.year, &title, None, target.year);
            hits.push(SearchHit {
                external_id: sid,
                kind,
                title,
                original_title: None,
                release_year: target.year,
                poster_url,
                score,
            });
            if hits.len() >= max_items {
                break;
            }
        }

        start = start.saturating_add(raw_len);
        if hits.len() >= max_items || (resp.total > 0 && start >= resp.total) {
            break;
        }
    }

    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    hits.truncate(max_items);
    Ok(hits)
}

pub fn resolve_identity(
    cfg: &DoubanConfig,
    external_id: &str,
    kind: MediaKind,
) -> Result<Vec<ExternalId>, ExtensionError> {
    let sid =
        extract_subject_id(external_id).ok_or_else(|| err_invalid("Invalid Douban subject ID"))?;
    lookup_identity(
        &sid,
        kind,
        cfg.enable_desktop_fallback,
        |source| match source {
            IdentitySource::Rexxar => get_rexxar_json::<SubjectHeader>(
                cfg,
                &format!("subject/{sid}"),
                &format!("{DESKTOP_HOST}/explore"),
                &[],
            )
            .map(Some),
            IdentitySource::Abstract => {
                fetch_abstract::<SubjectHeader>(cfg, &sid).and_then(|resp| {
                    check_abstract_status(resp.r)?;
                    Ok(if resp.r == 0 { resp.subject } else { None })
                })
            }
            IdentitySource::Desktop => {
                subject_html(cfg, &sid, kind, PageMode::Identity).map(|d| Some(d.header))
            }
            IdentitySource::H5 => {
                subject_html(cfg, &sid, kind, PageMode::H5).map(|d| Some(d.header))
            }
        },
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum IdentitySource {
    Rexxar,
    Abstract,
    Desktop,
    H5,
}

fn lookup_identity(
    sid: &str,
    kind: MediaKind,
    fallback: bool,
    mut fetch: impl FnMut(IdentitySource) -> Result<Option<SubjectHeader>, ExtensionError>,
) -> Result<Vec<ExternalId>, ExtensionError> {
    let mut evidence = SubjectIdentity::default();
    let mut failure = None;
    let mut rexxar_succeeded = false;
    for source in [
        IdentitySource::Rexxar,
        IdentitySource::Abstract,
        IdentitySource::H5,
        IdentitySource::Desktop,
    ] {
        if !fallback && source != IdentitySource::Rexxar {
            break;
        }
        if source == IdentitySource::Abstract && rexxar_succeeded {
            continue;
        }
        match fetch(source) {
            Ok(Some(header)) => {
                evidence.observe(&header, sid, kind)?;
                rexxar_succeeded = source == IdentitySource::Rexxar;
                if evidence.partial || evidence.matched(kind) {
                    break;
                }
            }
            Ok(None) => (),
            Err(e) if e.code == ErrorCode::NotFound => (),
            Err(e) if e.code == ErrorCode::Network => failure = Some(e),
            Err(e) => return Err(e),
        }
    }
    if let Some(value) = evidence.confirmed(kind) {
        Ok(vec![ExternalId {
            namespace: "imdb".into(),
            value,
        }])
    } else if let Some(error) = failure {
        Err(error)
    } else {
        Ok(Vec::new())
    }
}

pub fn get_subject_details(
    cfg: &DoubanConfig,
    external_id: &str,
    requested_kind: MediaKind,
    season: Option<i32>,
    episode: Option<i32>,
) -> Result<ScrapedMedia, ExtensionError> {
    let sid = extract_subject_id(external_id)
        .ok_or_else(|| err_invalid(format!("Invalid Douban subject ID: {external_id}")))?;

    let detail = fetch_rexxar_subject(cfg, &sid, requested_kind);
    let detail = match detail {
        Ok(d) => Some(d),
        Err(e)
            if cfg.enable_desktop_fallback
                && !matches!(
                    e.code,
                    ErrorCode::AuthRequired | ErrorCode::RateLimited | ErrorCode::NotFound
                ) =>
        {
            log_warn(format!(
                "Douban Rexxar detail failed for {sid} ({}); trying desktop abstract fallback",
                e.message
            ));
            fetch_desktop_summary(cfg, &sid, requested_kind)?
        }
        Err(e) => return Err(e),
    };

    let from_json = detail.is_some();
    let mut detail = match detail {
        Some(detail) => detail,
        None => subject_html(cfg, &sid, requested_kind, PageMode::Detail)?,
    };
    let mut evidence = SubjectIdentity::default();
    evidence.observe(&detail.header, &sid, requested_kind)?;
    // Both movie and TV summaries often contain names only. Use the typed roster
    // instead of guessing identities from names, order or numeric ID length.
    let missing_ids = |people: &[DoubanPersonRef]| people.iter().all(|p| p.ids().is_empty());
    let missing_characters = |people: &[DoubanPersonRef]| {
        !people.is_empty()
            && people.iter().all(|p| {
                p.character
                    .as_deref()
                    .and_then(crate::protocol::parse_character_name)
                    .is_none()
            })
    };
    if missing_ids(&detail.actors)
        || missing_ids(&detail.directors)
        || missing_characters(&detail.actors)
    {
        let celeb_path = if requested_kind == MediaKind::Tv {
            format!("tv/{sid}/celebrities")
        } else {
            format!("movie/{sid}/celebrities")
        };
        let referer = format!("{MOBILE_HOST}/movie/subject/{sid}/");
        let roster_res = get_rexxar_json::<CelebrityList>(cfg, &celeb_path, &referer, &[]).or_else(
            |err| {
                if requested_kind == MediaKind::Tv && err.code == ErrorCode::NotFound {
                    get_rexxar_json::<CelebrityList>(
                        cfg,
                        &format!("movie/{sid}/celebrities"),
                        &referer,
                        &[],
                    )
                } else {
                    Err(err)
                }
            },
        );
        match roster_res {
            Ok(roster) => {
                for (current, mut rich) in [
                    (&mut detail.directors, roster.directors),
                    (&mut detail.actors, roster.actors),
                ] {
                    let should_replace = (missing_ids(current) || missing_characters(current))
                        && rich.iter().any(|p| {
                            p.name.as_deref().is_some_and(|n| !n.trim().is_empty())
                                && (!p.ids().is_empty()
                                    || p.character
                                        .as_deref()
                                        .and_then(crate::protocol::parse_character_name)
                                        .is_some())
                        });
                    if should_replace {
                        // Keep unlisted names as placeholders; never assign IDs by name.
                        let names: HashSet<_> =
                            rich.iter().filter_map(|p| p.name.as_deref()).collect();
                        current.retain(|p| p.name.as_deref().is_some_and(|n| !names.contains(n)));
                        rich.append(current);
                        *current = rich;
                    }
                }
            }
            Err(e) if matches!(e.code, ErrorCode::Network | ErrorCode::NotFound) => (),
            Err(e) => return Err(e),
        }
    }
    let mut media = map_subject(&sid, requested_kind, detail)?;
    if cfg.enable_desktop_fallback && !evidence.partial && !evidence.matched(requested_kind) {
        match subject_html(cfg, &sid, requested_kind, PageMode::H5) {
            Ok(page) => evidence.observe(&page.header, &sid, requested_kind)?,
            Err(e) if matches!(e.code, ErrorCode::Network | ErrorCode::NotFound) => (),
            Err(e) => return Err(e),
        }
    }
    if from_json
        && cfg.enable_desktop_fallback
        && (media.poster_url.is_none() || !evidence.partial && !evidence.matched(requested_kind))
    {
        match subject_html(cfg, &sid, requested_kind, PageMode::Detail) {
            Ok(page) => {
                evidence.observe(&page.header, &sid, requested_kind)?;
                if media.poster_url.is_none() {
                    (media.poster_url, media.artworks) =
                        extract_poster_artworks(None, None, page.cover_url);
                }
            }
            Err(e) => {
                log_warn(format!(
                    "Douban desktop HTML enrichment skipped for {sid} ({})",
                    e.message
                ));
            }
        }
    }
    if let Some(value) = evidence.confirmed(requested_kind) {
        media.external_ids.push(ExternalId {
            namespace: "imdb".into(),
            value,
        });
    }

    if media.kind == MediaKind::Tv
        && let Some(ep_num) = episode
        && ep_num >= 1
    {
        let out_of_range = media
            .total_episodes
            .is_some_and(|total| total > 0 && ep_num as u32 > total);
        if !out_of_range
            && let Some(ep) = fetch_episode_info(cfg, &sid, season.unwrap_or(1), ep_num)
        {
            media.episode = Some(ep);
        }
    }

    Ok(media)
}

pub fn get_season_guide(
    cfg: &DoubanConfig,
    external_id: &str,
    season_number: i32,
) -> Result<ScrapedSeason, ExtensionError> {
    // Douban exposes no batch episode endpoint; do not loop over individual episodes.
    let media = get_subject_details(cfg, external_id, MediaKind::Tv, Some(season_number), None)?;
    Ok(ScrapedSeason {
        season_number,
        title: if season_number <= 1 {
            media.title
        } else {
            format!("Season {season_number}")
        },
        plot: media.plot,
        premiered: media.premiered,
        expected_episode_count: media.total_episodes,
        poster_fetch_auth: douban_image_auth(media.poster_url.as_deref()),
        poster_url: media.poster_url,
        episodes: Vec::new(),
        custom_fields: Vec::new(),
    })
}

pub fn scrape_media(
    cfg: &DoubanConfig,
    query: &ScrapeQuery,
) -> Result<Option<ScrapedMedia>, ExtensionError> {
    let mut direct = None;
    for ext in &query.external_ids {
        if ext.namespace.eq_ignore_ascii_case("douban") {
            let sid = extract_subject_id(&ext.value)
                .ok_or_else(|| err_invalid("Invalid Douban subject ID"))?;
            if direct.as_ref().is_some_and(|prev| prev != &sid) {
                return Err(err_invalid("Conflicting Douban subject IDs"));
            }
            direct = Some(sid);
        }
    }
    if let Some(sid) = direct {
        return get_subject_details(cfg, &sid, query.kind, query.season, query.episode).map(Some);
    }

    let hits = search_subjects(cfg, query, 10)?;
    let Some(best) = hits.first() else {
        return Ok(None);
    };
    if best.score < 0.55 {
        return Ok(None);
    }
    get_subject_details(
        cfg,
        &best.external_id,
        query.kind,
        query.season,
        query.episode,
    )
    .map(Some)
}

// ---------------------------------------------------------------------------
// Internal Fetchers & Mappers
// ---------------------------------------------------------------------------

fn fetch_rexxar_subject(
    cfg: &DoubanConfig,
    sid: &str,
    requested_kind: MediaKind,
) -> Result<DoubanSubjectDetail, ExtensionError> {
    // Generic endpoint works directly for both movies and TV shows in 1 request.
    let generic_path = format!("subject/{sid}");
    let generic_ref = format!("{DESKTOP_HOST}/explore");
    match get_rexxar_json::<DoubanSubjectDetail>(cfg, &generic_path, &generic_ref, &[]) {
        Ok(detail) => Ok(detail),
        Err(e) if matches!(e.code, ErrorCode::AuthRequired | ErrorCode::RateLimited) => Err(e),
        Err(_) => {
            let typed_seg = match requested_kind {
                MediaKind::Movie => "movie",
                MediaKind::Tv => "tv",
            };
            let typed_path = format!("{typed_seg}/{sid}");
            let typed_ref = format!("{MOBILE_HOST}/movie/subject/{sid}/");
            get_rexxar_json::<DoubanSubjectDetail>(cfg, &typed_path, &typed_ref, &[])
        }
    }
}

#[derive(Default)]
struct SubjectIdentity {
    imdb: Option<String>,
    typed: bool,
    series: bool,
    partial: bool,
}

impl SubjectIdentity {
    fn observe(
        &mut self,
        raw: &SubjectHeader,
        sid: &str,
        kind: MediaKind,
    ) -> Result<(), ExtensionError> {
        if raw.id.as_ref().map(|id| id.0.as_str()) != Some(sid) {
            return Err(err_invalid("Missing or mismatched Douban subject ID"));
        }
        for tag in [raw.kind.as_deref(), raw.subtype.as_deref()]
            .into_iter()
            .flatten()
        {
            let actual = match tag {
                "series" | "tv_series" => {
                    self.series = true;
                    MediaKind::Tv
                }
                "season" | "tv_season" | "episode" | "tv_episode" => {
                    self.partial = true;
                    MediaKind::Tv
                }
                _ => parse_media_kind(tag)
                    .ok_or_else(|| err_invalid("Unknown Douban subject type"))?,
            };
            if actual != kind {
                return Err(err_invalid("Conflicting Douban subject type"));
            }
            self.typed = true;
        }
        if let Some(tv) = raw.is_tv {
            if tv != (kind == MediaKind::Tv) {
                return Err(err_invalid("Conflicting Douban TV flag"));
            }
            self.typed = true;
        }
        let data = &raw.identity;
        self.series |= data.is_series == Some(true);
        self.partial |= data.is_season == Some(true)
            || data.is_series == Some(false) && kind == MediaKind::Tv
            || data.season.is_some()
            || data.season_number.is_some()
            || data.episode_number.is_some()
            || kind == MediaKind::Tv
                && raw
                    .title
                    .iter()
                    .chain(&raw.original_title)
                    .chain(&raw.aka)
                    .any(|t| crate::protocol::season_title(t));
        if kind == MediaKind::Movie
            && (self.series || self.partial || raw.episodes_count.unwrap_or(0) > 0)
        {
            return Err(err_invalid("Unexpected Douban TV metadata"));
        }
        for value in data
            .imdb_id
            .iter()
            .chain(&data.imdb)
            .chain(&data.imdb_url)
            .chain(&data.links)
            .filter(|v| !v.trim().is_empty())
        {
            let id = imdb_title(value)?;
            if self.imdb.as_deref().is_some_and(|other| other != id) {
                return Err(err_invalid("Conflicting Douban IMDb IDs"));
            }
            self.imdb = Some(id.into());
        }
        Ok(())
    }

    fn matched(&self, kind: MediaKind) -> bool {
        self.imdb.is_some()
            && self.typed
            && !self.partial
            && (kind == MediaKind::Movie || self.series)
    }

    fn confirmed(self, kind: MediaKind) -> Option<String> {
        if self.matched(kind) { self.imdb } else { None }
    }
}

fn map_subject(
    sid: &str,
    requested_kind: MediaKind,
    raw: DoubanSubjectDetail,
) -> Result<ScrapedMedia, ExtensionError> {
    let title = non_empty(raw.header.title).ok_or_else(|| {
        err(
            ErrorCode::Network,
            format!("Douban subject {sid} response missing title"),
        )
    })?;

    let kind = resolve_subject_kind(
        raw.header.kind.as_deref(),
        raw.header.subtype.as_deref(),
        raw.header.is_tv,
        requested_kind,
    );

    let original_title = non_empty(raw.header.original_title).filter(|orig| orig != &title);
    let plot = non_empty(raw.intro);
    let outline = non_empty(raw.card_subtitle);

    let premiered = raw
        .pubdate
        .iter()
        .find_map(|p| normalize_date(strip_pubdate_region(p)))
        .or_else(|| raw.release_date.as_deref().and_then(normalize_date));

    // Prefer Douban's explicit `year` field; do not overwrite with re-release pubdate.
    let release_year = raw
        .year
        .or_else(|| premiered.as_deref().and_then(parse_year));

    let runtime_seconds = raw.durations.iter().find_map(|d| parse_duration_seconds(d));

    let original_language = raw.languages.first().and_then(|lang| {
        host::resolve_locale(lang)
            .and_then(|loc| loc.iso639_1.or(Some(loc.bcp47)))
            .or_else(|| non_empty_str(lang))
    });

    let mut credits = Vec::new();
    for (role, people) in [
        (CreditRole::Director, raw.directors),
        (CreditRole::Actor, raw.actors),
    ] {
        let mut seen_credits = HashSet::new();
        for person in people {
            let external_ids = person.ids();
            let Some(name) = non_empty(person.name) else {
                continue;
            };
            let key = external_ids
                .iter()
                .map(|id| (id.namespace.clone(), id.value.clone()))
                .collect::<Vec<_>>();
            if !seen_credits.insert((key, name.clone())) {
                continue;
            }
            let profile_url = person
                .pic
                .and_then(|pic| pic.large.or(pic.normal))
                .or_else(|| person.avatar.as_ref().and_then(crate::person::image_url));
            let profile_fetch_auth = douban_image_auth(profile_url.as_deref());
            credits.push(ScrapedCredit {
                original_name: non_empty(person.name_en.or(person.latin_name))
                    .filter(|n| n != &name),
                name,
                role,
                character: person
                    .character
                    .as_deref()
                    .and_then(crate::protocol::parse_character_name),
                external_ids,
                profile_url,
                profile_fetch_auth,
            });
        }
    }

    let mut ratings = Vec::new();
    if let Some(r) = raw.rating
        && let Some(rating) = build_rating(r.value, r.max, r.count)
    {
        ratings.push(rating);
    }

    let (poster_url, artworks) = extract_poster_artworks(raw.cover, raw.pic, raw.cover_url);
    let total_episodes = raw.header.episodes_count.filter(|&n| n > 0);

    let mut custom_fields = Vec::new();
    custom_fields.push(CustomField {
        key: "douban_url".to_owned(),
        label: None,
        value: subject_web_url(sid),
        kind: Some(CustomFieldKind::Url),
    });

    let aka = dedup_strings(raw.header.aka);
    if !aka.is_empty() {
        custom_fields.push(CustomField {
            key: "aka".to_owned(),
            label: None,
            value: aka.join(" / "),
            kind: Some(CustomFieldKind::Text),
        });
    }
    let pubdates = dedup_strings(raw.pubdate);
    if !pubdates.is_empty() {
        custom_fields.push(CustomField {
            key: "pubdate".to_owned(),
            label: None,
            value: pubdates.join(" / "),
            kind: Some(CustomFieldKind::Text),
        });
    }
    if let Some(info) = non_empty(raw.episodes_info) {
        custom_fields.push(CustomField {
            key: "episodes_info".to_owned(),
            label: None,
            value: info,
            kind: Some(CustomFieldKind::Text),
        });
    }
    if !raw.trailers.is_empty() {
        let mut seen_trailer = HashSet::new();
        let trailer_items: Vec<serde_json::Value> = raw
            .trailers
            .into_iter()
            .filter_map(|t| {
                let id = non_empty(t.id.map(|v| v.0))?;
                if !seen_trailer.insert(id.clone()) {
                    return None;
                }
                let url = non_empty(t.sharing_url)?;
                Some(serde_json::json!({
                    "id": id,
                    "title": non_empty(t.title),
                    "url": url,
                    "runtime": non_empty(t.runtime),
                }))
            })
            .collect();
        if !trailer_items.is_empty()
            && let Ok(json_str) = serde_json::to_string(&trailer_items)
        {
            custom_fields.push(CustomField {
                key: "trailers".to_owned(),
                label: None,
                value: json_str,
                kind: Some(CustomFieldKind::Json),
            });
        }
    }

    Ok(ScrapedMedia {
        kind,
        primary_external_id: sid.to_owned(),
        title,
        original_title,
        plot,
        outline,
        tagline: None,
        release_year,
        premiered,
        runtime_seconds,
        content_rating: None,
        genres: dedup_strings(raw.genres),
        tags: Vec::new(),
        countries: dedup_strings(raw.countries),
        original_language,
        studios: Vec::new(),
        ratings,
        external_ids: vec![ExternalId {
            namespace: "douban".to_owned(),
            value: sid.to_owned(),
        }],
        credits,
        poster_url,
        backdrop_url: None,
        logo_url: None,
        artworks,
        status: None,
        total_seasons: None,
        total_episodes,
        last_aired_date: None,
        next_air_date: None,
        air_schedule: None,
        seasons: Vec::new(),
        season: None,
        episode: None,
        custom_fields,
    })
}

fn fetch_episode_info(
    cfg: &DoubanConfig,
    sid: &str,
    season_number: i32,
    episode_number: i32,
) -> Option<ScrapedEpisode> {
    let path = format!("tv/{sid}/forum_topics");
    let referer = format!("{MOBILE_HOST}/movie/subject/{sid}/");
    let params = [
        ("start", "0".to_owned()),
        ("count", "1".to_owned()),
        ("episode", episode_number.to_string()),
    ];
    let resp: ForumTopicsResponse = match get_rexxar_json(cfg, &path, &referer, &params) {
        Ok(r) => r,
        Err(e) => {
            if e.code != ErrorCode::NotFound {
                log_warn(format!(
                    "Douban episode {episode_number} lookup failed for {sid}: {}",
                    e.message
                ));
            }
            return None;
        }
    };
    let ep = resp.episode?;
    if ep.number != Some(episode_number) {
        return None;
    }
    let title = non_empty(ep.title).unwrap_or_else(|| format!("Episode {episode_number}"));
    let premiered = ep.broadcast_date.as_deref().and_then(normalize_date);
    let plot = non_empty(ep.summary);
    Some(ScrapedEpisode {
        season_number,
        episode_number,
        absolute_number: None,
        title,
        plot,
        premiered,
        runtime_seconds: None,
        rating: None,
        still_url: None,
        still_fetch_auth: None,
        custom_fields: Vec::new(),
        linked_movie_ids: Vec::new(),
        airs_before_season: None,
        airs_before_episode: None,
        airs_after_season: None,
    })
}

fn search_desktop_suggest(
    cfg: &DoubanConfig,
    keyword: &str,
    query_year: Option<i32>,
    requested_kind: MediaKind,
    max_items: usize,
) -> Result<Vec<SearchHit>, ExtensionError> {
    let url = format!("{DESKTOP_HOST}/j/subject_suggest");
    let referer = format!("{DESKTOP_HOST}/");
    let params = [("q", keyword.to_owned())];
    let items: Vec<DesktopSuggestItem> = get_json(cfg, &url, &referer, &params)?;

    let mut hits = Vec::new();
    let mut seen = HashSet::new();
    for item in items {
        let sid_from_url = item.url.as_deref().and_then(extract_subject_id);
        let sid_from_id = item.id.as_ref().and_then(|v| extract_subject_id(&v.0));
        // Filter out non-subject entries (e.g. celebrities) by preferring /subject/{sid}/ URLs.
        let Some(sid) = sid_from_url.or(sid_from_id) else {
            continue;
        };
        if let Some(url_str) = item.url.as_deref()
            && !url_str.contains("/subject/")
        {
            continue;
        }
        let Some(title) = non_empty(item.title) else {
            continue;
        };
        if !seen.insert(sid.clone()) {
            continue;
        }
        let orig = non_empty(item.sub_title).filter(|s| s != &title);
        let score = score_title_year(keyword, query_year, &title, orig.as_deref(), item.year);
        hits.push(SearchHit {
            external_id: sid,
            kind: requested_kind,
            title,
            original_title: orig,
            release_year: item.year,
            poster_url: non_empty(item.img),
            score,
        });
        if hits.len() >= max_items {
            break;
        }
    }
    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    Ok(hits)
}

fn fetch_abstract<T: serde::de::DeserializeOwned>(
    cfg: &DoubanConfig,
    sid: &str,
) -> Result<DesktopAbstractResponse<T>, ExtensionError> {
    let url = format!("{DESKTOP_HOST}/j/subject_abstract");
    get_json(
        cfg,
        &url,
        &format!("{DESKTOP_HOST}/"),
        &[("subject_id", sid.to_owned())],
    )
}

fn fetch_desktop_summary(
    cfg: &DoubanConfig,
    sid: &str,
    requested_kind: MediaKind,
) -> Result<Option<DoubanSubjectDetail>, ExtensionError> {
    match fetch_abstract(cfg, sid) {
        Ok(resp) => desktop_summary(resp, sid, requested_kind),
        Err(e) if matches!(e.code, ErrorCode::Network | ErrorCode::NotFound) => Ok(None),
        Err(e) => Err(e),
    }
}

fn check_abstract_status(status: i64) -> Result<(), ExtensionError> {
    match status {
        401 => return Err(err(ErrorCode::AuthRequired, "Douban login required")),
        403 | 418 | 429 => return Err(err(ErrorCode::RateLimited, "Douban rate or risk limited")),
        _ => {}
    }
    Ok(())
}

fn desktop_summary(
    resp: DesktopAbstractResponse,
    sid: &str,
    requested_kind: MediaKind,
) -> Result<Option<DoubanSubjectDetail>, ExtensionError> {
    check_abstract_status(resp.r)?;
    let Some(subj) = resp.subject else {
        return Ok(None);
    };
    if subj.id.as_ref().is_some_and(|id| id.0.trim() != sid)
        || resolve_subject_kind(None, subj.subtype.as_deref(), subj.is_tv, requested_kind)
            != requested_kind
    {
        return Err(err_invalid("Mismatched Douban desktop subject"));
    }
    let title = non_empty(subj.title).map(|t| normalize_abstract_title(&t, subj.release_year));
    let has_metadata = subj.release_year.is_some()
        || subj.rate.is_some_and(|v| v > 0.0 && v <= 10.0)
        || subj
            .types
            .iter()
            .chain(&subj.directors)
            .chain(&subj.actors)
            .any(|s| !s.trim().is_empty())
        || subj
            .duration
            .as_deref()
            .and_then(parse_duration_seconds)
            .is_some()
        || subj
            .episodes_count
            .as_ref()
            .is_some_and(|v| v.0.parse::<u32>().is_ok_and(|n| n > 0));
    if resp.r != 0
        || subj.id.is_none()
        || title.as_deref().is_none_or(str::is_empty)
        || !has_metadata
    {
        return Ok(None);
    }
    let people = |names: Vec<String>| {
        names
            .into_iter()
            .map(|name| DoubanPersonRef { name: Some(name), ..Default::default() })
            .collect()
    };
    let detail = DoubanSubjectDetail {
        header: SubjectHeader {
            id: subj.id,
            identity: subj.identity,
            subtype: subj.subtype,
            is_tv: subj.is_tv,
            title,
            episodes_count: subj.episodes_count.and_then(|n| n.0.parse().ok()),
            ..Default::default()
        },
        cover_url: non_empty(subj.cover_url).or(subj.img),
        year: subj.release_year,
        genres: subj.types,
        countries: subj.region.into_iter().collect(),
        durations: subj.duration.into_iter().collect(),
        directors: people(subj.directors),
        actors: people(subj.actors),
        rating: subj.rate.map(|value| DoubanRating {
            value: Some(value),
            max: Some(10.0),
            count: None,
        }),
        ..Default::default()
    };
    Ok(Some(detail))
}

#[derive(Clone, Copy, PartialEq)]
enum PageMode {
    Detail,
    Identity,
    H5,
}

fn check_page_identity(sid: &str, urls: &[String], mode: PageMode) -> Result<(), ExtensionError> {
    let expected = subject_web_url(sid);
    let h5 = crate::protocol::h5_url(sid);
    let mobile = format!("{MOBILE_HOST}/movie/subject/{sid}");
    if (urls.is_empty() && mode != PageMode::H5)
        || urls.iter().any(|url| {
            let path = url.trim().split(['?', '#']).next().unwrap_or_default();
            let path = path.strip_suffix('/').unwrap_or(path);
            path != expected.trim_end_matches('/')
                && !(mode == PageMode::H5 && (path == h5 || path == mobile))
        })
    {
        return Err(err_invalid("Missing or mismatched Douban page identity"));
    }
    Ok(())
}

fn h5_row(header: &mut SubjectHeader, label: &str, value: &str) -> Result<(), ExtensionError> {
    use crate::protocol::{H5_MOVIE_LABELS, H5_SEASON_LABELS, H5_TV_LABELS};
    let value = value.trim();
    if value.is_empty() || value == "-" {
        return Ok(());
    }
    if crate::protocol::imdb_label(label) {
        if value.starts_with("tt") || value.starts_with("http") {
            header.identity.links.push(value.into());
        }
    } else if H5_SEASON_LABELS.contains(&label) {
        header.identity.is_season = Some(true);
    } else if H5_TV_LABELS.contains(&label) || H5_MOVIE_LABELS.contains(&label) {
        let tv = H5_TV_LABELS.contains(&label);
        if header.is_tv.replace(tv).is_some_and(|old| old != tv) {
            return Err(err_invalid("Conflicting Douban H5 media type"));
        }
    }
    Ok(())
}

fn subject_html(
    cfg: &DoubanConfig,
    sid: &str,
    requested_kind: MediaKind,
    mode: PageMode,
) -> Result<DoubanSubjectDetail, ExtensionError> {
    let url = if mode == PageMode::H5 {
        crate::protocol::h5_url(sid)
    } else {
        subject_web_url(sid)
    };
    let page = crate::client::get_subject_html(cfg, &url)?;
    let mut urls = Vec::new();
    for (selector, attr) in [
        ("link[rel=canonical]", "href"),
        ("meta[property='og:url']", "content"),
    ] {
        for node in page.css(selector)? {
            urls.push(node.attr(attr)?.unwrap_or_default());
        }
    }
    check_page_identity(sid, &urls, mode)?;
    let meta = |key: &str| -> Result<Option<String>, ExtensionError> {
        let nodes = page.css(&format!("meta[property='og:{key}']"))?;
        Ok(non_empty(
            nodes
                .first()
                .map(|n| n.attr("content"))
                .transpose()?
                .flatten(),
        ))
    };
    let mut is_tv = None;
    for node in page.css("meta[property='og:type']")? {
        let kind = node.attr("content")?.unwrap_or_default();
        let actual = match kind.as_str() {
            "video.movie" | "movie" => MediaKind::Movie,
            "video.tv_show" | "tv_show" | "tv" => MediaKind::Tv,
            _ => return Err(err_invalid("Unexpected Douban page type")),
        };
        is_tv = Some(actual == MediaKind::Tv);
        if actual != requested_kind {
            return Err(err_invalid("Mismatched Douban page type"));
        }
    }
    let texts = |selector: &str| -> Result<Vec<String>, ExtensionError> {
        let mut values = Vec::new();
        for node in page.css(selector)? {
            if let Some(value) = non_empty_str(&node.text()?) {
                values.push(value);
            }
        }
        Ok(values)
    };
    let first = |selector: &str| -> Result<Option<String>, ExtensionError> {
        Ok(texts(selector)?.into_iter().next())
    };
    let title = first("h1 [property='v:itemreviewed']")?.or(meta("title")?);
    let original_title = if mode == PageMode::H5 {
        first("h1")?.or(first("title")?)
    } else {
        None
    };
    let mut identity = IdentityEvidence::default();
    for script in texts("script[type='application/ld+json']")? {
        let Ok(doc) = serde_json::from_str::<serde_json::Value>(&script) else {
            continue;
        };
        let Some(url) = doc["url"].as_str() else {
            continue;
        };
        if extract_subject_id(url).as_deref() != Some(sid) {
            if matches!(
                doc["@type"].as_str(),
                Some("Movie" | "TVSeries" | "TVEpisode" | "TVSeason")
            ) {
                return Err(err_invalid("Mismatched Douban structured subject"));
            }
            continue;
        }
        match doc["@type"].as_str() {
            Some("TVSeries") => {
                identity.is_series = Some(true);
                is_tv = Some(true);
            }
            Some("TVSeason" | "TVEpisode") => identity.is_season = Some(true),
            Some("Movie") if requested_kind == MediaKind::Tv => {
                return Err(err_invalid("Conflicting Douban structured type"));
            }
            Some("Movie") => is_tv = Some(false),
            _ => continue,
        }
        identity.season_number = doc.get("seasonNumber").cloned().or(identity.season_number);
    }
    let mut header = SubjectHeader {
        id: Some(StringOrInt(sid.into())),
        is_tv,
        identity,
        title,
        original_title,
        ..Default::default()
    };
    if mode == PageMode::H5 {
        let rows = page.css("table tr")?;
        if rows.is_empty() {
            return Err(err_invalid("Missing Douban H5 subject table"));
        }
        for row in rows {
            let cells = row.css("th, td")?;
            let [key, value] = cells.as_slice() else {
                continue;
            };
            let label = key.text()?;
            let label = label.trim().trim_end_matches([':', '：']).trim();
            h5_row(&mut header, label, &value.text()?)?;
            if crate::protocol::imdb_label(label) {
                for link in value.css("a[href*='imdb.com/title/']")? {
                    header
                        .identity
                        .links
                        .push(link.attr("href")?.unwrap_or_default());
                }
            }
        }
    } else {
        for node in page.css("#info a[href*='imdb.com/title/']")? {
            header
                .identity
                .links
                .push(node.attr("href")?.unwrap_or_default());
        }
        for info in texts("#info")? {
            for rest in info.split("IMDb:").skip(1) {
                if let Some(id) = rest
                    .split_whitespace()
                    .next()
                    .filter(|s| s.starts_with("tt"))
                {
                    header.identity.links.push(id.to_owned());
                }
            }
        }
    }
    if mode != PageMode::Detail {
        return Ok(DoubanSubjectDetail {
            header,
            ..Default::default()
        });
    }
    let people = |selector: &str| -> Result<Vec<DoubanPersonRef>, ExtensionError> {
        let mut refs = Vec::new();
        for node in page.css(selector)? {
            refs.push(DoubanPersonRef {
                url: node.attr("href")?,
                name: non_empty_str(&node.text()?),
                ..Default::default()
            });
        }
        Ok(refs)
    };
    let year = first("h1 .year")?.and_then(|s| s.trim_matches(['(', ')']).parse().ok());
    let rating = DoubanRating {
        value: first("[property='v:average']")?.and_then(|s| s.parse().ok()),
        count: first("[property='v:votes']")?.and_then(|s| s.parse().ok()),
        max: Some(10.0),
    };
    Ok(DoubanSubjectDetail {
        header,
        year,
        intro: first("[property='v:summary']")?.or(meta("description")?),
        cover_url: meta("image")?.or(page
            .css("#mainpic img")?
            .first()
            .map(|n| n.attr("src"))
            .transpose()?
            .flatten()),
        pubdate: texts("[property='v:initialReleaseDate']")?,
        durations: texts("[property='v:runtime']")?,
        genres: texts("[property='v:genre']")?,
        directors: people("[rel='v:directedBy']")?,
        actors: people("[rel='v:starring']")?,
        rating: Some(rating),
        ..Default::default()
    })
}

pub fn parse_media_kind(raw: &str) -> Option<MediaKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "movie" => Some(MediaKind::Movie),
        "tv" => Some(MediaKind::Tv),
        _ => None,
    }
}

fn resolve_subject_kind(
    kind: Option<&str>,
    subtype: Option<&str>,
    is_tv: Option<bool>,
    fallback: MediaKind,
) -> MediaKind {
    if let Some(k) = kind.and_then(parse_media_kind) {
        return k;
    }
    if let Some(k) = subtype.and_then(parse_media_kind) {
        return k;
    }
    if let Some(tv) = is_tv {
        return if tv { MediaKind::Tv } else { MediaKind::Movie };
    }
    fallback
}

pub fn build_rating(
    value: Option<f64>,
    max: Option<f64>,
    vote_count: Option<i64>,
) -> Option<ScrapedRating> {
    let val = value?;
    let max_val = max.filter(|m| m.is_finite() && *m > 0.0).unwrap_or(10.0);
    if !val.is_finite() || val <= 0.0 || val > max_val {
        return None;
    }
    Some(ScrapedRating {
        provider: "douban".to_owned(),
        value: val,
        max_value: Some(max_val),
        vote_count: vote_count.filter(|&c| c > 0),
    })
}

pub(crate) fn douban_image_auth(url: Option<&str>) -> Option<ArtworkFetchAuth> {
    let u = url?;
    if u.contains("doubanio.com") {
        Some(ArtworkFetchAuth::StaticHeaders(vec![Header {
            name: "Referer".to_owned(),
            value: "https://movie.douban.com/".to_owned(),
        }]))
    } else {
        None
    }
}

fn extract_poster_artworks(
    cover: Option<DoubanCover>,
    pic: Option<DoubanPic>,
    cover_url: Option<String>,
) -> (Option<String>, Vec<ScrapedArtwork>) {
    let mut artworks = Vec::new();
    let mut seen = HashSet::new();

    let mut push_art = |url: Option<String>, width: Option<u32>, height: Option<u32>| {
        if let Some(mut u) = non_empty(url) {
            if u.starts_with("//") {
                u.insert_str(0, "https:");
            }
            if !(u.starts_with("https://") || u.starts_with("http://")) || !seen.insert(u.clone()) {
                return;
            }
            let fetch_auth = douban_image_auth(Some(&u));
            artworks.push(ScrapedArtwork {
                kind: ArtworkKind::Poster,
                url: u,
                width,
                height,
                language: None,
                score: None,
                fetch_auth,
            });
        }
    };

    if let Some(c) = cover {
        if let Some(img) = c.image {
            if let Some(large) = img.large {
                push_art(large.url, large.width, large.height);
            }
            if let Some(normal) = img.normal {
                push_art(normal.url, normal.width, normal.height);
            }
        }
        push_art(c.url, None, None);
    }
    if let Some(p) = pic {
        push_art(p.large, None, None);
        push_art(p.normal, None, None);
    }
    push_art(cover_url, None, None);

    let primary = artworks.first().map(|a| a.url.clone());
    (primary, artworks)
}

fn dedup_strings(items: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in items {
        if let Some(s) = non_empty_str(&item)
            && seen.insert(s.clone())
        {
            out.push(s);
        }
    }
    out
}

#[cfg(test)]
mod desktop_tests {
    #[test]
    fn credit_ids_use_typed_evidence_not_names_or_number_length() {
        let ids = |raw: serde_json::Value| {
            serde_json::from_value::<DoubanPersonRef>(raw)
                .unwrap()
                .ids()
                .into_iter()
                .map(|id| (id.namespace, id.value))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(serde_json::json!({"id":"1054521","type":"celebrity",
            "uri":"douban://douban.com/celebrity/1054521?subject_id=27260288",
            "url":"https://movie.douban.com/celebrity/1054521/"})),
            [
                ("douban".into(), "1054521".into()),
                ("douban_personage".into(), "27260288".into())
            ]
        );
        assert_eq!(
            ids(serde_json::json!({"url":"/personage/1054521/"})),
            [("douban_personage".into(), "1054521".into())]
        );
        assert!(ids(serde_json::json!({"id":1054521,"name":"Unknown"})).is_empty());
        assert!(
            ids(serde_json::json!({"type":"celebrity","id":1054521,"url":"/celebrity/123/"}))
                .is_empty()
        );
    }

    #[test]
    fn poster_candidates_normalize_before_selection_and_deduplication() {
        let url = "https://img1.doubanio.com/view/photo/l/public/p1.jpg";
        let pic = super::DoubanPic {
            large: Some("/placeholder.jpg".into()),
            normal: Some(url.trim_start_matches("https:").into()),
        };
        let (primary, arts) = super::extract_poster_artworks(None, Some(pic), Some(url.into()));
        assert_eq!(primary.as_deref(), Some(url));
        assert_eq!(arts.len(), 1);
        assert_eq!(arts[0].url, url);
    }
    use super::*;

    #[test]
    fn incomplete_summary_can_fall_back_but_conflicts_and_access_denials_stop() {
        let summary = |body: &str| {
            desktop_summary(serde_json::from_str(body).unwrap(), "42", MediaKind::Movie)
        };
        assert!(
            summary(r#"{"subject":{"id":42,"title":"Film"}}"#)
                .unwrap()
                .is_none()
        );
        assert!(summary(r#"{"subject":{"id":43,"title":"Film"}}"#).is_err());
        assert!(summary(r#"{"subject":{"id":42,"is_tv":true}}"#).is_err());
        assert!(matches!(
            summary(r#"{"r":401}"#).unwrap_err().code,
            ErrorCode::AuthRequired
        ));
        assert!(matches!(
            summary(r#"{"r":429}"#).unwrap_err().code,
            ErrorCode::RateLimited
        ));
        let raw = summary(r#"{"subject":{"id":42,"title":"Film (2020)","release_year":"2020","rate":"8.5","duration":"90min","img":"//example.org/cover.jpg"}}"#).unwrap().unwrap();
        let media = map_subject("42", MediaKind::Movie, raw).unwrap();
        assert_eq!(media.title, "Film");
        assert_eq!(
            media.poster_url.as_deref(),
            Some("https://example.org/cover.jpg")
        );
        assert_eq!(media.runtime_seconds, Some(5400));
        assert_eq!(media.ratings[0].value, 8.5);
    }

    #[test]
    fn every_page_identity_must_match_the_requested_subject_and_origin() {
        let canonical = subject_web_url("42");
        assert!(check_page_identity("42", &[], PageMode::Detail).is_err());
        assert!(
            check_page_identity(
                "42",
                &[canonical.clone(), format!("{canonical}?from=home")],
                PageMode::Detail
            )
            .is_ok()
        );
        for other in [
            subject_web_url("420"),
            format!("{canonical}reviews/"),
            "https://example.org/subject/42/".into(),
        ] {
            assert!(
                check_page_identity("42", &[canonical.clone(), other], PageMode::Detail).is_err()
            );
        }
    }

    #[test]
    fn imdb_requires_matching_subject_and_unambiguous_level() {
        let resolve = |body: &str, kind| {
            let raw = serde_json::from_str(body).unwrap();
            let mut identity = SubjectIdentity::default();
            identity.observe(&raw, "42", kind)?;
            Ok::<_, ExtensionError>(identity.confirmed(kind))
        };
        let movie =
            r#"{"id":42,"type":"movie","imdb_url":"https://www.imdb.com/title/tt1234567/?ref_=x"}"#;
        assert_eq!(
            resolve(movie, MediaKind::Movie).unwrap().as_deref(),
            Some("tt1234567")
        );
        assert!(resolve(movie, MediaKind::Tv).is_err());
        assert!(resolve(&movie.replace("42", "420"), MediaKind::Movie).is_err());
        assert!(
            resolve(
                &movie.replace("www.imdb.com", "other.imdb.com"),
                MediaKind::Movie
            )
            .is_err()
        );
        let tv = r#"{"id":42,"type":"tv","imdb_id":"tt1234567"}"#;
        assert!(resolve(tv, MediaKind::Tv).unwrap().is_none());
        let series = tv.replace("tv", "tv_series");
        assert_eq!(
            resolve(&series, MediaKind::Tv).unwrap().as_deref(),
            Some("tt1234567")
        );
        for marker in [
            r#""season_number":1"#,
            r#""original_title":"Show Season 2""#,
        ] {
            assert!(
                resolve(&series.replace('}', &format!(",{marker}}}")), MediaKind::Tv)
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[test]
    fn page_cannot_override_json_identity() {
        let mut identity = SubjectIdentity::default();
        let mut raw: SubjectHeader =
            serde_json::from_str(r#"{"id":42,"type":"movie","imdb":"tt1234567"}"#).unwrap();
        identity.observe(&raw, "42", MediaKind::Movie).unwrap();
        raw.identity.imdb = None;
        raw.identity
            .links
            .push("https://www.imdb.com/title/tt7654321/".into());
        assert!(identity.observe(&raw, "42", MediaKind::Movie).is_err());
        for bad in [
            "42x",
            "https://example.org/subject/42/",
            "/subject/42/reviews/",
        ] {
            assert!(extract_subject_id(bad).is_none());
        }
    }

    #[test]
    fn identity_stops_on_match_or_denial_and_preserves_network_errors() {
        use IdentitySource::*;
        let movie =
            || serde_json::from_str::<SubjectHeader>(r#"{"id":42,"type":"movie"}"#).unwrap();
        let mut calls = vec![];
        let ids = lookup_identity("42", MediaKind::Movie, true, |source| {
            calls.push(source);
            let mut header = movie();
            if source == H5 {
                header.identity.imdb_id = Some("tt1234567".into());
            }
            Ok(Some(header))
        })
        .unwrap();
        assert_eq!(calls, [Rexxar, H5]);
        assert_eq!(ids[0].value, "tt1234567");
        let denied = lookup_identity("42", MediaKind::Movie, true, |source| match source {
            Rexxar => Ok(Some(movie())),
            H5 => Err(err(ErrorCode::AuthRequired, "login")),
            _ => panic!("unexpected request after successful JSON or denial"),
        });
        assert_eq!(denied.unwrap_err().code, ErrorCode::AuthRequired);
        for failed in [false, true] {
            let result = lookup_identity("42", MediaKind::Movie, true, |source| match source {
                Rexxar => Ok(Some(movie())),
                H5 if failed => Err(err(ErrorCode::Network, "timeout")),
                _ => Ok(None),
            });
            if failed {
                assert_eq!(result.unwrap_err().code, ErrorCode::Network);
            } else {
                assert!(result.unwrap().is_empty());
            }
        }
    }

    #[test]
    fn h5_requires_matching_urls_and_type_and_rejects_conflicting_rows() {
        let url = crate::protocol::h5_url("42");
        assert_eq!(extract_subject_id(&url).as_deref(), Some("42"));
        check_page_identity("42", &[], PageMode::H5).unwrap();
        check_page_identity("42", &[url.clone(), subject_web_url("42")], PageMode::H5).unwrap();
        for other in [
            crate::protocol::h5_url("420"),
            format!("{url}/more"),
            url.replace("www.", "evil."),
        ] {
            assert!(check_page_identity("42", &[url.clone(), other], PageMode::H5).is_err());
        }
        let mut header = SubjectHeader {
            id: Some(StringOrInt("42".into())),
            ..Default::default()
        };
        h5_row(&mut header, "Other", "tt9999999").unwrap();
        h5_row(&mut header, "IMDb", " tt1234567 ").unwrap();
        let mut evidence = SubjectIdentity::default();
        evidence.observe(&header, "42", MediaKind::Movie).unwrap();
        assert!(!evidence.matched(MediaKind::Movie));
        h5_row(
            &mut header,
            crate::protocol::H5_MOVIE_LABELS[0],
            "2026-01-01",
        )
        .unwrap();
        evidence.observe(&header, "42", MediaKind::Movie).unwrap();
        assert!(evidence.matched(MediaKind::Movie));
        h5_row(&mut header, "IMDB", "tt7654321").unwrap();
        assert!(evidence.observe(&header, "42", MediaKind::Movie).is_err());
    }

    #[test]
    fn detail_and_lightweight_projection_agree_on_series_level() {
        let json = r#"{"id":42,"type":"tv","is_series":true,"imdb_id":"tt1234567","season_number":2,"cover_url":"https://example.org/poster"}"#;
        let detail: DoubanSubjectDetail = serde_json::from_str(json).unwrap();
        for header in [detail.header, serde_json::from_str(json).unwrap()] {
            let mut evidence = SubjectIdentity::default();
            evidence.observe(&header, "42", MediaKind::Tv).unwrap();
            assert_eq!(evidence.imdb.as_deref(), Some("tt1234567"));
            assert!(evidence.partial);
            assert!(!evidence.matched(MediaKind::Tv));
        }
    }
}
