use std::collections::BTreeMap;

use cue_extension_sdk::{
    AirSchedule, ArtworkKind, CreditRole, CustomField, CustomFieldKind, ExtensionGuest,
    ScrapeQuery, ScrapedArtwork, ScrapedCredit, ScrapedEpisode, ScrapedMedia, ScrapedRating,
    ScrapedSeason, ScraperGuest, SearchHit, SeriesStatus, export_extension,
    prelude::{
        ErrorCode, ExtensionError, ExternalId, HttpClient, MediaKind, config_or_default, err,
        err_internal, err_invalid, err_not_found, host, language_chain, non_empty, non_empty_str,
        score_title_year, today_iso_utc,
    },
};
use serde::{Deserialize, Serialize};

const DEFAULT_BASE_URL: &str = "https://graphql.anilist.co";
const DEFAULT_UA: &str = "CueMediaServer/0.1 (https://github.com/Ocyss/cue)";

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct AniListConfig {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    include_adult: bool,
    #[serde(default = "default_base_url")]
    base_url: String,
}

fn default_base_url() -> String {
    DEFAULT_BASE_URL.to_owned()
}

impl Default for AniListConfig {
    fn default() -> Self {
        Self {
            access_token: String::new(),
            include_adult: false,
            base_url: default_base_url(),
        }
    }
}

impl AniListConfig {
    fn effective_base_url(&self) -> &str {
        let s = self.base_url.trim().trim_end_matches('/');
        if s.is_empty() { DEFAULT_BASE_URL } else { s }
    }

    fn build_client(&self) -> HttpClient {
        let mut b = HttpClient::builder()
            .base_url(self.effective_base_url())
            .default_header("Accept", "application/json")
            .default_header("User-Agent", DEFAULT_UA)
            .default_timeout_ms(15_000);
        let tok = self.access_token.trim();
        if !tok.is_empty() {
            b = b.default_header("Authorization", format!("Bearer {tok}"));
        }
        b.build()
    }
}

// ---------------------------------------------------------------------------
// GraphQL Transport
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct GraphQlRequest<'a, V: Serialize> {
    query: &'a str,
    variables: V,
}

#[derive(Deserialize)]
struct GraphQlError {
    #[serde(default)]
    message: String,
    status: Option<u16>,
}

#[derive(Deserialize)]
struct GraphQlResponse<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<GraphQlError>,
}

fn anilist_graphql<V: Serialize, T: serde::de::DeserializeOwned>(
    cfg: &AniListConfig,
    query: &str,
    variables: V,
) -> Result<T, ExtensionError> {
    let client = cfg.build_client();
    let req_body = GraphQlRequest { query, variables };
    let resp = client.post("").json(&req_body).send()?;

    if resp.status == 429 {
        host::report_rate_limit(cfg.effective_base_url(), "AniList HTTP 429 Too Many Requests");
        return Err(err(
            ErrorCode::RateLimited,
            "AniList rate limited (HTTP 429)",
        ));
    }
    if resp.status == 401 || resp.status == 403 {
        return Err(err(
            ErrorCode::AuthRequired,
            format!("AniList authentication failed (HTTP {})", resp.status),
        ));
    }
    if resp.status >= 500 {
        return Err(err(
            ErrorCode::Network,
            format!("AniList upstream error (HTTP {})", resp.status),
        ));
    }

    let parsed: GraphQlResponse<T> = serde_json::from_slice(&resp.body).map_err(|e| {
        if resp.status == 404 {
            return err_not_found("AniList media not found");
        }
        err_internal(format!(
            "AniList JSON decode failed (HTTP {}): {e}",
            resp.status
        ))
    })?;

    if !parsed.errors.is_empty() {
        let first_status = parsed.errors.iter().find_map(|e| e.status);
        let msg = parsed
            .errors
            .iter()
            .map(|e| e.message.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("; ");
        let msg = if msg.is_empty() {
            format!("AniList GraphQL error (HTTP {})", resp.status)
        } else {
            format!("AniList GraphQL error: {msg}")
        };

        if first_status == Some(429) {
            host::report_rate_limit(cfg.effective_base_url(), &msg);
            return Err(err(ErrorCode::RateLimited, msg));
        }
        if resp.status == 404 || first_status == Some(404) {
            return Err(err_not_found(msg));
        }
        if first_status == Some(401) || first_status == Some(403) {
            return Err(err(ErrorCode::AuthRequired, msg));
        }
        if parsed.data.is_none() {
            return Err(err_internal(msg));
        }
    }

    if resp.status == 404 {
        return Err(err_not_found("AniList media not found"));
    }

    parsed
        .data
        .ok_or_else(|| err_not_found("AniList returned empty data"))
}

// ---------------------------------------------------------------------------
// GraphQL Queries
// ---------------------------------------------------------------------------

const HEALTH_QUERY: &str = r#"
query {
  Media(id: 1, type: ANIME) {
    id
  }
}
"#;

const SEARCH_QUERY: &str = r#"
query ($search: String!, $perPage: Int, $isAdult: Boolean) {
  Page(page: 1, perPage: $perPage) {
    media(search: $search, type: ANIME, isAdult: $isAdult, sort: [SEARCH_MATCH, POPULARITY_DESC]) {
      id
      idMal
      format
      title {
        romaji
        english
        native
      }
      synonyms
      countryOfOrigin
      startDate {
        year
        month
        day
      }
      seasonYear
      coverImage {
        extraLarge
        large
        medium
      }
    }
  }
}
"#;

const DETAIL_QUERY: &str = r#"
query ($id: Int, $idMal: Int) {
  Media(id: $id, idMal: $idMal, type: ANIME) {
    id
    idMal
    format
    status(version: 2)
    description(asHtml: false)
    title {
      romaji
      english
      native
    }
    startDate {
      year
      month
      day
    }
    endDate {
      year
      month
      day
    }
    season
    seasonYear
    episodes
    duration
    countryOfOrigin
    source(version: 3)
    isAdult
    coverImage {
      extraLarge
      large
      medium
    }
    bannerImage
    genres
    tags {
      name
      rank
      isGeneralSpoiler
      isMediaSpoiler
      isAdult
    }
    averageScore
    meanScore
    popularity
    nextAiringEpisode {
      airingAt
      episode
    }
    airingSchedule(page: 1, perPage: 25) {
      pageInfo {
        hasNextPage
      }
      nodes {
        episode
        airingAt
      }
    }
    streamingEpisodes {
      title
      thumbnail
    }
    studios(sort: [IS_MAIN, ID]) {
      edges {
        isMain
        node {
          name
          isAnimationStudio
        }
      }
    }
    staff(sort: [RELEVANCE, ID], perPage: 15) {
      edges {
        role
        node {
          id
          name {
            full
            native
          }
          image {
            large
          }
        }
      }
    }
    characters(sort: [ROLE, RELEVANCE, ID], perPage: 15) {
      edges {
        role
        node {
          name {
            full
            native
          }
        }
        voiceActors(language: JAPANESE, sort: [RELEVANCE, ID]) {
          id
          name {
            full
            native
          }
          image {
            large
          }
        }
      }
    }
    rankings {
      rank
      type
      allTime
    }
    externalLinks {
      site
      url
      isDisabled
    }
  }
}
"#;

const AIRING_SCHEDULE_QUERY: &str = r#"
query ($id: Int!, $page: Int!) {
  Media(id: $id, type: ANIME) {
    id
    episodes
    duration
    countryOfOrigin
    startDate {
      year
      month
      day
    }
    coverImage {
      extraLarge
      large
    }
    airingSchedule(page: $page, perPage: 25) {
      pageInfo {
        hasNextPage
      }
      nodes {
        episode
        airingAt
      }
    }
    streamingEpisodes {
      title
      thumbnail
    }
  }
}
"#;

// ---------------------------------------------------------------------------
// DTOs
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct HealthData {
    #[serde(rename = "Media")]
    media: Option<IdOnly>,
}

#[derive(Deserialize)]
struct IdOnly {
    #[allow(dead_code)]
    id: u64,
}

#[derive(Deserialize)]
struct SearchData {
    #[serde(rename = "Page")]
    page: Option<SearchPage>,
}

#[derive(Deserialize)]
struct SearchPage {
    #[serde(default)]
    media: Vec<SearchMedia>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchMedia {
    id: u64,
    format: Option<String>,
    title: Option<MediaTitle>,
    #[serde(default)]
    synonyms: Vec<String>,
    country_of_origin: Option<String>,
    start_date: Option<FuzzyDate>,
    season_year: Option<i32>,
    cover_image: Option<MediaCoverImage>,
}

#[derive(Deserialize)]
struct DetailData {
    #[serde(rename = "Media")]
    media: Option<AniListMedia>,
}

#[derive(Deserialize)]
struct MediaTitle {
    romaji: Option<String>,
    english: Option<String>,
    native: Option<String>,
}

#[derive(Deserialize)]
struct FuzzyDate {
    year: Option<i32>,
    month: Option<u8>,
    day: Option<u8>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MediaCoverImage {
    extra_large: Option<String>,
    large: Option<String>,
    medium: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MediaTag {
    name: String,
    rank: Option<i32>,
    #[serde(default)]
    is_general_spoiler: bool,
    #[serde(default)]
    is_media_spoiler: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AiringNode {
    episode: i32,
    airing_at: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    #[serde(default)]
    has_next_page: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AiringScheduleConnection {
    page_info: Option<PageInfo>,
    #[serde(default)]
    nodes: Vec<AiringNode>,
}

#[derive(Deserialize)]
struct StreamingEpisode {
    title: Option<String>,
    thumbnail: Option<String>,
}

#[derive(Deserialize)]
struct StudioConnection {
    #[serde(default)]
    edges: Vec<StudioEdge>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StudioEdge {
    #[serde(default)]
    is_main: bool,
    node: Option<StudioNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StudioNode {
    name: String,
    #[serde(default)]
    is_animation_studio: bool,
}

#[derive(Deserialize)]
struct StaffConnection {
    #[serde(default)]
    edges: Vec<StaffEdge>,
}

#[derive(Deserialize)]
struct StaffEdge {
    role: Option<String>,
    node: Option<StaffNode>,
}

#[derive(Deserialize)]
struct StaffNode {
    id: u64,
    name: Option<PersonName>,
    image: Option<PersonImage>,
}

#[derive(Deserialize)]
struct CharacterConnection {
    #[serde(default)]
    edges: Vec<CharacterEdge>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CharacterEdge {
    node: Option<CharacterNode>,
    #[serde(default)]
    voice_actors: Vec<StaffNode>,
}

#[derive(Deserialize)]
struct CharacterNode {
    name: Option<PersonName>,
}

#[derive(Deserialize)]
struct PersonName {
    full: Option<String>,
    native: Option<String>,
}

#[derive(Deserialize)]
struct PersonImage {
    large: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MediaRank {
    rank: u32,
    #[serde(rename = "type")]
    rank_type: String,
    #[serde(default)]
    all_time: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExternalLink {
    site: String,
    url: Option<String>,
    #[serde(default)]
    is_disabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AniListMedia {
    id: u64,
    id_mal: Option<u64>,
    format: Option<String>,
    status: Option<String>,
    description: Option<String>,
    title: Option<MediaTitle>,
    start_date: Option<FuzzyDate>,
    end_date: Option<FuzzyDate>,
    season: Option<String>,
    season_year: Option<i32>,
    episodes: Option<u32>,
    duration: Option<i64>,
    country_of_origin: Option<String>,
    source: Option<String>,
    #[serde(default)]
    is_adult: bool,
    cover_image: Option<MediaCoverImage>,
    banner_image: Option<String>,
    #[serde(default)]
    genres: Vec<String>,
    #[serde(default)]
    tags: Vec<MediaTag>,
    average_score: Option<i32>,
    mean_score: Option<i32>,
    popularity: Option<i64>,
    next_airing_episode: Option<AiringNode>,
    airing_schedule: Option<AiringScheduleConnection>,
    #[serde(default)]
    streaming_episodes: Vec<StreamingEpisode>,
    studios: Option<StudioConnection>,
    staff: Option<StaffConnection>,
    characters: Option<CharacterConnection>,
    #[serde(default)]
    rankings: Vec<MediaRank>,
    #[serde(default)]
    external_links: Vec<ExternalLink>,
}

#[derive(Deserialize)]
struct AiringPageData {
    #[serde(rename = "Media")]
    media: Option<AiringMediaPage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AiringMediaPage {
    episodes: Option<u32>,
    duration: Option<i64>,
    country_of_origin: Option<String>,
    start_date: Option<FuzzyDate>,
    cover_image: Option<MediaCoverImage>,
    airing_schedule: Option<AiringScheduleConnection>,
    #[serde(default)]
    streaming_episodes: Vec<StreamingEpisode>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

enum LookupId {
    AniList(u64),
    Mal(u64),
}

fn parse_anilist_id(raw: &str) -> Option<u64> {
    let s = raw
        .trim()
        .trim_start_matches("anilist:")
        .trim_start_matches("al:");
    s.parse::<u64>().ok().filter(|&v| v > 0)
}

fn parse_mal_id(raw: &str) -> Option<u64> {
    let s = raw
        .trim()
        .trim_start_matches("mal:")
        .trim_start_matches("myanimelist:");
    s.parse::<u64>().ok().filter(|&v| v > 0)
}

fn parse_lookup_id(raw: &str) -> Option<LookupId> {
    let t = raw.trim();
    if let Some(rest) = t
        .strip_prefix("mal:")
        .or_else(|| t.strip_prefix("myanimelist:"))
    {
        return rest.trim().parse::<u64>().ok().filter(|&v| v > 0).map(LookupId::Mal);
    }
    parse_anilist_id(t).map(LookupId::AniList)
}

fn format_to_kind(format: Option<&str>, fallback: MediaKind) -> MediaKind {
    match format.map(str::trim) {
        Some("MOVIE") => MediaKind::Movie,
        Some("TV" | "TV_SHORT" | "OVA" | "ONA" | "SPECIAL" | "MUSIC") => MediaKind::Tv,
        _ => fallback,
    }
}

fn status_to_series_status(status: Option<&str>) -> SeriesStatus {
    match status.map(str::trim) {
        Some("FINISHED") => SeriesStatus::Ended,
        Some("RELEASING") => SeriesStatus::Airing,
        Some("NOT_YET_RELEASED") => SeriesStatus::Planned,
        Some("CANCELLED") => SeriesStatus::Canceled,
        Some("HIATUS") => SeriesStatus::Hiatus,
        _ => SeriesStatus::Unknown,
    }
}

fn format_fuzzy_date(d: Option<&FuzzyDate>) -> Option<String> {
    let d = d?;
    let y = d.year?;
    let m = d.month?;
    let day = d.day?;
    if !(1880..=2200).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    Some(format!("{y:04}-{m:02}-{day:02}"))
}

fn country_to_native_lang(country: Option<&str>) -> Option<&'static str> {
    match country.map(|c| c.trim().to_ascii_uppercase()).as_deref() {
        Some("JP") => Some("ja"),
        Some("CN" | "TW" | "HK") => Some("zh"),
        Some("KR") => Some("ko"),
        Some("US" | "GB" | "CA" | "AU") => Some("en"),
        Some("FR") => Some("fr"),
        _ => None,
    }
}

fn prefer_native_title(languages: &[String], country: Option<&str>) -> bool {
    let native_lang = country_to_native_lang(country);
    for raw in languages {
        let t = raw.trim();
        if t.eq_ignore_ascii_case("original") {
            return true;
        }
        if let Some(loc) = host::resolve_locale(t)
            && let Some(iso) = loc.iso639_1.as_deref()
        {
            if Some(iso) == native_lang {
                return true;
            }
            if iso == "en" {
                return false;
            }
        }
    }
    false
}

fn pick_title(
    title: Option<&MediaTitle>,
    languages: &[String],
    country: Option<&str>,
) -> Option<String> {
    let t = title?;
    let english = t.english.as_deref().and_then(non_empty_str);
    let romaji = t.romaji.as_deref().and_then(non_empty_str);
    let native = t.native.as_deref().and_then(non_empty_str);

    if prefer_native_title(languages, country) {
        native.or(romaji).or(english)
    } else {
        english.or(romaji).or(native)
    }
}

fn pick_person_name(name: Option<&PersonName>, prefer_native: bool) -> Option<String> {
    let n = name?;
    let native = n.native.as_deref().and_then(non_empty_str);
    let full = n.full.as_deref().and_then(non_empty_str);
    if prefer_native {
        native.or(full)
    } else {
        full.or(native)
    }
}

fn pick_cover_url(img: Option<&MediaCoverImage>) -> Option<String> {
    let img = img?;
    non_empty(img.extra_large.clone())
        .or_else(|| non_empty(img.large.clone()))
        .or_else(|| non_empty(img.medium.clone()))
}

/// Converts a Unix timestamp (seconds) plus timezone offset (seconds) into
/// `("YYYY-MM-DD", "HH:MM", iso_weekday 1..=7)` using Howard Hinnant's civil calendar algorithm.
fn unix_ts_to_local_parts(unix_secs: i64, offset_secs: i64) -> (String, String, u8) {
    let local = unix_secs.saturating_add(offset_secs);
    let days = local.div_euclid(86_400);
    let secs_of_day = local.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;

    // 1970-01-01 was Thursday (ISO weekday 4).
    let iso_weekday = ((days + 3).rem_euclid(7) + 1) as u8;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    (
        format!("{year:04}-{m:02}-{d:02}"),
        format!("{hour:02}:{minute:02}"),
        iso_weekday,
    )
}

fn schedule_tz_for_country(country: Option<&str>) -> (i64, &'static str) {
    match country.map(|c| c.trim().to_ascii_uppercase()).as_deref() {
        Some("JP") => (9 * 3600, "Asia/Tokyo"),
        Some("CN" | "TW" | "HK") => (8 * 3600, "Asia/Shanghai"),
        Some("KR") => (9 * 3600, "Asia/Seoul"),
        _ => (0, "UTC"),
    }
}

/// Strips simple HTML tags and common entities from AniList descriptions.
fn clean_description(raw: &str) -> Option<String> {
    let normalized = raw
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("<BR>", "\n")
        .replace("</p>", "\n");

    let mut stripped = String::with_capacity(normalized.len());
    let mut in_tag = false;
    for ch in normalized.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => stripped.push(ch),
            _ => {}
        }
    }

    let decoded = stripped
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ");

    let mut lines = Vec::new();
    let mut prev_blank = false;
    for line in decoded.lines() {
        let t = line.trim();
        if t.is_empty() {
            if !prev_blank && !lines.is_empty() {
                lines.push("");
                prev_blank = true;
            }
        } else {
            lines.push(t);
            prev_blank = false;
        }
    }
    let result = lines.join("\n").trim().to_owned();
    if result.is_empty() {
        None
    } else {
        Some(result)
    }
}

/// Parses streaming episode titles like `"Episode 1 - Asteroid Blues"` into `(1, Some("Asteroid Blues"))`.
fn parse_streaming_episode_title(raw: &str) -> Option<(i32, Option<String>)> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("Episode ")
        .or_else(|| trimmed.strip_prefix("episode "))
        .or_else(|| trimmed.strip_prefix("Ep. "))
        .or_else(|| trimmed.strip_prefix("Ep "))?;

    let digits_end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if digits_end == 0 {
        return None;
    }
    let ep_num = rest[..digits_end].parse::<i32>().ok().filter(|&n| n > 0)?;
    let tail = rest[digits_end..]
        .trim_start_matches([' ', '-', '–', '—', ':', '.'])
        .trim();
    let sub_title = (!tail.is_empty()).then(|| tail.to_owned());
    Some((ep_num, sub_title))
}

fn format_enum_label(raw: &str) -> String {
    raw.split('_')
        .filter(|p| !p.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    let mut s = first.to_uppercase().to_string();
                    s.push_str(&chars.as_str().to_ascii_lowercase());
                    s
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn map_staff_role(role: &str) -> CreditRole {
    let lower = role.to_ascii_lowercase();
    if lower.contains("director") && !lower.contains("art director") && !lower.contains("sound director")
    {
        CreditRole::Director
    } else if lower.contains("original creator") || lower.contains("original story") {
        CreditRole::Creator
    } else if lower.contains("series composition")
        || lower.contains("script")
        || lower.contains("screenplay")
        || lower.contains("writer")
    {
        CreditRole::Writer
    } else if lower.contains("music") || lower.contains("composer") {
        CreditRole::Composer
    } else if lower.contains("producer") {
        CreditRole::Producer
    } else if lower.contains("editing") || lower.contains("editor") {
        CreditRole::Editor
    } else if lower.contains("photography") || lower.contains("cinematograph") {
        CreditRole::Cinematographer
    } else {
        CreditRole::Other
    }
}

fn fetch_remaining_airing_nodes(
    cfg: &AniListConfig,
    media_id: u64,
    initial: Option<AiringScheduleConnection>,
) -> Vec<AiringNode> {
    let mut nodes = Vec::new();
    let mut has_next = false;
    if let Some(conn) = initial {
        nodes.extend(conn.nodes);
        has_next = conn.page_info.is_some_and(|p| p.has_next_page);
    }

    let mut page = 2u32;
    while has_next && page <= 5 {
        let vars = serde_json::json!({ "id": media_id, "page": page });
        let Ok(resp) = anilist_graphql::<_, AiringPageData>(cfg, AIRING_SCHEDULE_QUERY, vars) else {
            break;
        };
        let Some(conn) = resp.media.and_then(|m| m.airing_schedule) else {
            break;
        };
        has_next = conn.page_info.is_some_and(|p| p.has_next_page);
        if conn.nodes.is_empty() {
            break;
        }
        nodes.extend(conn.nodes);
        page += 1;
    }

    nodes
}

fn build_episodes_and_schedule(
    airing_nodes: &[AiringNode],
    streaming_eps: &[StreamingEpisode],
    season_number: i32,
    duration_secs: Option<i64>,
    country: Option<&str>,
) -> (Vec<ScrapedEpisode>, Option<AirSchedule>) {
    let (tz_offset, tz_name) = schedule_tz_for_country(country);

    let mut by_ep: BTreeMap<i32, ScrapedEpisode> = BTreeMap::new();
    let mut weekday_counts = [0u32; 8];
    let mut time_counts: BTreeMap<String, u32> = BTreeMap::new();

    for node in airing_nodes {
        if node.episode <= 0 {
            continue;
        }
        let (iso_date, hhmm, wd) = unix_ts_to_local_parts(node.airing_at, tz_offset);
        if (1..=7).contains(&wd) {
            weekday_counts[wd as usize] += 1;
        }
        *time_counts.entry(hhmm).or_insert(0) += 1;

        by_ep.entry(node.episode).or_insert_with(|| ScrapedEpisode {
            season_number,
            episode_number: node.episode,
            absolute_number: Some(node.episode),
            title: format!("Episode {}", node.episode),
            plot: None,
            premiered: Some(iso_date),
            runtime_seconds: duration_secs,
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

    for (idx, se) in streaming_eps.iter().enumerate() {
        let parsed = se
            .title
            .as_deref()
            .and_then(parse_streaming_episode_title);
        let (ep_num, sub_title) = match parsed {
            Some((n, t)) => (n, t),
            None => ((idx + 1) as i32, se.title.as_deref().and_then(non_empty_str)),
        };
        let thumb = se.thumbnail.as_deref().and_then(non_empty_str);

        by_ep
            .entry(ep_num)
            .and_modify(|ep| {
                if let Some(t) = &sub_title {
                    ep.title = t.clone();
                }
                if ep.still_url.is_none() {
                    ep.still_url = thumb.clone();
                }
            })
            .or_insert_with(|| ScrapedEpisode {
                season_number,
                episode_number: ep_num,
                absolute_number: Some(ep_num),
                title: sub_title.unwrap_or_else(|| format!("Episode {ep_num}")),
                plot: None,
                premiered: None,
                runtime_seconds: duration_secs,
                rating: None,
                still_url: thumb,
                still_fetch_auth: None,
                custom_fields: Vec::new(),
                linked_movie_ids: Vec::new(),
                airs_before_season: None,
                airs_before_episode: None,
                airs_after_season: None,
            });
    }

    let dominant_weekday = weekday_counts
        .iter()
        .enumerate()
        .skip(1)
        .max_by_key(|&(_, c)| c)
        .filter(|&(_, &c)| c > 0)
        .map(|(wd, _)| wd as u8);

    let dominant_time = time_counts
        .into_iter()
        .max_by_key(|(_, c)| *c)
        .map(|(t, _)| t);

    let schedule = dominant_weekday.map(|wd| AirSchedule {
        weekdays: vec![wd],
        time: dominant_time,
        timezone: Some(tz_name.to_owned()),
    });

    (by_ep.into_values().collect(), schedule)
}

fn fetch_media_detail(
    cfg: &AniListConfig,
    lookup: LookupId,
    fallback_kind: MediaKind,
    season_num: Option<i32>,
    episode_num: Option<i32>,
    languages: &[String],
) -> Result<ScrapedMedia, ExtensionError> {
    let vars = match lookup {
        LookupId::AniList(id) => serde_json::json!({ "id": id }),
        LookupId::Mal(id_mal) => serde_json::json!({ "idMal": id_mal }),
    };

    let data: DetailData = anilist_graphql(cfg, DETAIL_QUERY, vars)?;
    let media = data
        .media
        .ok_or_else(|| err_not_found("AniList media not found"))?;

    let kind = format_to_kind(media.format.as_deref(), fallback_kind);
    let sn = season_num.unwrap_or(1);
    let country = media.country_of_origin.as_deref();
    let prefer_native = prefer_native_title(languages, country);

    let title = pick_title(media.title.as_ref(), languages, country)
        .unwrap_or_else(|| format!("AniList {}", media.id));
    let original_title = media.title.as_ref().and_then(|t| {
        t.native
            .as_deref()
            .and_then(non_empty_str)
            .or_else(|| t.romaji.as_deref().and_then(non_empty_str))
    });

    let premiered = format_fuzzy_date(media.start_date.as_ref());
    let release_year = media
        .start_date
        .as_ref()
        .and_then(|d| d.year)
        .or(media.season_year);
    let runtime_seconds = media.duration.filter(|&m| m > 0).map(|m| m * 60);
    let plot = media.description.as_deref().and_then(clean_description);

    // Artworks
    let poster_url = pick_cover_url(media.cover_image.as_ref());
    let backdrop_url = non_empty(media.banner_image.clone());
    let mut artworks = Vec::new();
    if let Some(url) = &poster_url {
        artworks.push(ScrapedArtwork {
            kind: ArtworkKind::Poster,
            url: url.clone(),
            width: None,
            height: None,
            language: None,
            score: None,
            fetch_auth: None,
        });
    }
    if let Some(url) = &backdrop_url {
        artworks.push(ScrapedArtwork {
            kind: ArtworkKind::Banner,
            url: url.clone(),
            width: None,
            height: None,
            language: None,
            score: None,
            fetch_auth: None,
        });
        artworks.push(ScrapedArtwork {
            kind: ArtworkKind::Backdrop,
            url: url.clone(),
            width: None,
            height: None,
            language: None,
            score: None,
            fetch_auth: None,
        });
    }

    // Ratings (AniList native 0-100 scale)
    let mut ratings = Vec::new();
    if let Some(score) = media.average_score.or(media.mean_score).filter(|&s| s > 0) {
        ratings.push(ScrapedRating {
            provider: "anilist".to_owned(),
            value: score as f64,
            max_value: Some(100.0),
            vote_count: media.popularity.filter(|&v| v >= 0),
        });
    }

    // External IDs (AniList + Cross-ID MAL)
    let mut external_ids = vec![ExternalId {
        namespace: "anilist".to_owned(),
        value: media.id.to_string(),
    }];
    if let Some(mal_id) = media.id_mal.filter(|&id| id > 0) {
        external_ids.push(ExternalId {
            namespace: "mal".to_owned(),
            value: mal_id.to_string(),
        });
    }

    // Studios
    let mut studios = Vec::new();
    let mut main_studio: Option<String> = None;
    if let Some(sc) = media.studios {
        for edge in sc.edges {
            if let Some(node) = edge.node
                && let Some(name) = non_empty_str(&node.name)
            {
                if edge.is_main && main_studio.is_none() {
                    main_studio = Some(name.clone());
                }
                if (edge.is_main || node.is_animation_studio) && !studios.contains(&name) {
                    studios.push(name);
                }
            }
        }
    }

    // Credits (staff + voice actors)
    let mut credits = Vec::new();
    if let Some(staff) = media.staff {
        for edge in staff.edges {
            let Some(node) = edge.node else { continue };
            let Some(name) = pick_person_name(node.name.as_ref(), prefer_native) else {
                continue;
            };
            let role = edge
                .role
                .as_deref()
                .map(map_staff_role)
                .unwrap_or(CreditRole::Other);
            credits.push(ScrapedCredit {
                name,
                role,
                character: None,
                original_name: node.name.and_then(|n| non_empty(n.native)),
                external_ids: vec![ExternalId {
                    namespace: "anilist".into(),
                    value: node.id.to_string(),
                }],
                profile_url: node.image.and_then(|i| non_empty(i.large)),
                profile_fetch_auth: None,
            });
        }
    }
    if let Some(chars) = media.characters {
        for edge in chars.edges {
            let char_name = edge
                .node
                .and_then(|c| pick_person_name(c.name.as_ref(), prefer_native));
            if let Some(va) = edge.voice_actors.into_iter().next()
                && let Some(va_name) = pick_person_name(va.name.as_ref(), prefer_native)
            {
                credits.push(ScrapedCredit {
                    name: va_name,
                    role: CreditRole::VoiceActor,
                    character: char_name,
                    original_name: va.name.and_then(|n| non_empty(n.native)),
                    external_ids: vec![ExternalId {
                        namespace: "anilist".into(),
                        value: va.id.to_string(),
                    }],
                    profile_url: va.image.and_then(|i| non_empty(i.large)),
                    profile_fetch_auth: None,
                });
            }
        }
    }

    // Genres & non-spoiler tags
    let mut genres: Vec<String> = media
        .genres
        .into_iter()
        .filter_map(|g| non_empty_str(&g))
        .collect();
    if !genres.iter().any(|g| g.eq_ignore_ascii_case("animation") || g.eq_ignore_ascii_case("anime")) {
        genres.insert(0, "Animation".to_owned());
    }

    let mut tags: Vec<String> = media
        .tags
        .into_iter()
        .filter(|t| !t.is_media_spoiler && !t.is_general_spoiler && t.rank.unwrap_or(0) >= 60)
        .take(10)
        .filter_map(|t| non_empty_str(&t.name))
        .collect();
    if media.is_adult && !tags.iter().any(|t| t == "18+") {
        tags.push("18+".to_owned());
    }

    // Custom fields (label: None for host i18n)
    let mut custom_fields = Vec::new();
    if let Some(best_rank) = media
        .rankings
        .iter()
        .find(|r| r.all_time && r.rank_type == "RATED" && r.rank > 0)
        .or_else(|| {
            media
                .rankings
                .iter()
                .find(|r| r.all_time && r.rank_type == "POPULAR" && r.rank > 0)
        })
    {
        custom_fields.push(CustomField {
            key: "anilist_rank".to_owned(),
            label: None,
            value: format!("#{}", best_rank.rank),
            kind: Some(CustomFieldKind::Badge),
        });
    }
    if let Some(fmt) = media.format.as_deref().and_then(non_empty_str) {
        custom_fields.push(CustomField {
            key: "platform".to_owned(),
            label: None,
            value: fmt,
            kind: Some(CustomFieldKind::Badge),
        });
    }
    if let Some(st) = &main_studio {
        custom_fields.push(CustomField {
            key: "animation_studio".to_owned(),
            label: None,
            value: st.clone(),
            kind: Some(CustomFieldKind::Text),
        });
    }
    if let (Some(season), Some(year)) = (media.season.as_deref(), media.season_year) {
        custom_fields.push(CustomField {
            key: "anilist_season".to_owned(),
            label: None,
            value: format!("{} {year}", format_enum_label(season)),
            kind: Some(CustomFieldKind::Badge),
        });
    }
    if let Some(src) = media.source.as_deref().and_then(non_empty_str) {
        custom_fields.push(CustomField {
            key: "source_material".to_owned(),
            label: None,
            value: format_enum_label(&src),
            kind: Some(CustomFieldKind::Badge),
        });
    }
    if let Some(link) = media
        .external_links
        .iter()
        .find(|l| !l.is_disabled && l.site.eq_ignore_ascii_case("Official Site"))
        && let Some(url) = link.url.as_deref().and_then(non_empty_str)
    {
        custom_fields.push(CustomField {
            key: "homepage".to_owned(),
            label: None,
            value: url,
            kind: Some(CustomFieldKind::Url),
        });
    }

    // TV seasons, episodes & airing schedule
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
        let airing_nodes = fetch_remaining_airing_nodes(cfg, media.id, media.airing_schedule);
        let (eps, mut sched) = build_episodes_and_schedule(
            &airing_nodes,
            &media.streaming_episodes,
            sn,
            runtime_seconds,
            country,
        );

        let today = today_iso_utc();
        let (tz_offset, tz_name) = schedule_tz_for_country(country);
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
        if let Some(next_node) = &media.next_airing_episode {
            let (iso, hhmm, wd) = unix_ts_to_local_parts(next_node.airing_at, tz_offset);
            next_a = Some(iso);
            if sched.is_none() {
                sched = Some(AirSchedule {
                    weekdays: vec![wd],
                    time: Some(hhmm),
                    timezone: Some(tz_name.to_owned()),
                });
            }
        }
        if last_a.is_none() {
            last_a = format_fuzzy_date(media.end_date.as_ref());
        }

        let total_ep = media
            .episodes
            .filter(|&n| n > 0)
            .or_else(|| (!eps.is_empty()).then_some(eps.len() as u32));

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
            Some(status_to_series_status(media.status.as_deref())),
            total_ep,
            last_a,
            next_a,
            sched,
        )
    } else {
        (Vec::new(), None, None, None, None, None, None, None)
    };

    let countries: Vec<String> = country
        .and_then(non_empty_str)
        .map(|c| c.to_ascii_uppercase())
        .into_iter()
        .collect();

    Ok(ScrapedMedia {
        kind,
        primary_external_id: media.id.to_string(),
        title,
        original_title,
        plot,
        outline: None,
        tagline: None,
        release_year,
        premiered,
        runtime_seconds,
        content_rating: media.is_adult.then(|| "18+".to_owned()),
        genres,
        tags,
        countries,
        original_language: country_to_native_lang(country).map(str::to_owned),
        studios,
        ratings,
        external_ids,
        credits,
        poster_url,
        backdrop_url,
        logo_url: None,
        artworks,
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

// ---------------------------------------------------------------------------
// Extension Entrypoints
// ---------------------------------------------------------------------------

struct AniListScraper;

impl ExtensionGuest for AniListScraper {
    fn health() -> Result<String, ExtensionError> {
        let cfg: AniListConfig = config_or_default();
        let resp: HealthData = anilist_graphql(&cfg, HEALTH_QUERY, serde_json::json!({}))?;
        if resp.media.is_none() {
            return Err(err_internal("AniList health query returned empty media"));
        }
        Ok("ok (AniList GraphQL API reachable)".to_owned())
    }
}

impl ScraperGuest for AniListScraper {
    fn search(query: ScrapeQuery, limit: u32) -> Result<Vec<SearchHit>, ExtensionError> {
        let cfg: AniListConfig = config_or_default();
        let keyword = query.title.trim();
        if keyword.is_empty() {
            return Ok(Vec::new());
        }
        let chain = language_chain(&query.languages, "en-US");
        let per_page = limit.clamp(1, 25);
        let is_adult = if cfg.include_adult {
            serde_json::Value::Null
        } else {
            serde_json::Value::Bool(false)
        };

        let vars = serde_json::json!({
            "search": keyword,
            "perPage": per_page,
            "isAdult": is_adult,
        });
        let resp: SearchData = anilist_graphql(&cfg, SEARCH_QUERY, vars)?;
        let items = resp.page.map(|p| p.media).unwrap_or_default();

        let mut hits = Vec::with_capacity(items.len());
        for m in items {
            let country = m.country_of_origin.as_deref();
            let title = pick_title(m.title.as_ref(), &chain, country)
                .unwrap_or_else(|| m.id.to_string());
            let original_title = m.title.as_ref().and_then(|t| {
                t.native
                    .as_deref()
                    .and_then(non_empty_str)
                    .or_else(|| t.romaji.as_deref().and_then(non_empty_str))
            });
            let year = m
                .start_date
                .as_ref()
                .and_then(|d| d.year)
                .or(m.season_year);
            let kind = format_to_kind(m.format.as_deref(), query.kind);

            // Score across english, romaji, native, and synonyms so non-Latin queries rank accurately.
            let mut best_score = score_title_year(
                keyword,
                query.year,
                &title,
                original_title.as_deref(),
                year,
            );
            if let Some(t) = &m.title {
                for alt in [&t.english, &t.romaji, &t.native].into_iter().flatten() {
                    let s = score_title_year(keyword, query.year, alt, None, year);
                    if s > best_score {
                        best_score = s;
                    }
                }
            }
            for syn in &m.synonyms {
                let s = score_title_year(keyword, query.year, syn, None, year);
                if s > best_score {
                    best_score = s;
                }
            }
            if kind != query.kind {
                best_score = (best_score - 0.12).max(0.0);
            }

            hits.push(SearchHit {
                external_id: m.id.to_string(),
                kind,
                title,
                original_title,
                release_year: year,
                poster_url: pick_cover_url(m.cover_image.as_ref()),
                score: best_score,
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
        let cfg: AniListConfig = config_or_default();
        let lookup = parse_lookup_id(&external_id)
            .ok_or_else(|| err_invalid(format!("Invalid AniList ID: {external_id}")))?;
        let chain = language_chain(&languages, "en-US");
        fetch_media_detail(&cfg, lookup, kind, season, episode, &chain)
    }

    fn get_season_episodes(
        external_id: String,
        season_number: i32,
        _languages: Vec<String>,
    ) -> Result<ScrapedSeason, ExtensionError> {
        let cfg: AniListConfig = config_or_default();
        let id = parse_anilist_id(&external_id)
            .ok_or_else(|| err_invalid(format!("Invalid AniList ID: {external_id}")))?;

        let vars = serde_json::json!({ "id": id, "page": 1 });
        let first_page: AiringPageData = anilist_graphql(&cfg, AIRING_SCHEDULE_QUERY, vars)?;
        let media = first_page
            .media
            .ok_or_else(|| err_not_found("AniList media not found"))?;

        let duration_secs = media.duration.filter(|&m| m > 0).map(|m| m * 60);
        let premiered = format_fuzzy_date(media.start_date.as_ref());
        let poster_url = pick_cover_url(media.cover_image.as_ref());
        let airing_nodes = fetch_remaining_airing_nodes(&cfg, id, media.airing_schedule);
        let (eps, _) = build_episodes_and_schedule(
            &airing_nodes,
            &media.streaming_episodes,
            season_number,
            duration_secs,
            media.country_of_origin.as_deref(),
        );

        let expected = media
            .episodes
            .filter(|&n| n > 0)
            .or_else(|| (!eps.is_empty()).then_some(eps.len() as u32));

        Ok(ScrapedSeason {
            season_number,
            title: format!("Season {season_number}"),
            plot: None,
            premiered,
            expected_episode_count: expected,
            poster_url,
            poster_fetch_auth: None,
            episodes: eps,
            custom_fields: Vec::new(),
        })
    }

    fn scrape(query: ScrapeQuery) -> Result<Option<ScrapedMedia>, ExtensionError> {
        let cfg: AniListConfig = config_or_default();
        let chain = language_chain(&query.languages, "en-US");

        // 1. Direct AniList ID
        for ext in &query.external_ids {
            if (ext.namespace.eq_ignore_ascii_case("anilist")
                || ext.namespace.eq_ignore_ascii_case("al"))
                && let Some(id) = parse_anilist_id(&ext.value)
            {
                return fetch_media_detail(
                    &cfg,
                    LookupId::AniList(id),
                    query.kind,
                    query.season,
                    query.episode,
                    &chain,
                )
                .map(Some);
            }
        }

        // 2. Cross-ID lookup via MyAnimeList ID
        for ext in &query.external_ids {
            if (ext.namespace.eq_ignore_ascii_case("mal")
                || ext.namespace.eq_ignore_ascii_case("myanimelist"))
                && let Some(mal_id) = parse_mal_id(&ext.value)
            {
                match fetch_media_detail(
                    &cfg,
                    LookupId::Mal(mal_id),
                    query.kind,
                    query.season,
                    query.episode,
                    &chain,
                ) {
                    Ok(media) => return Ok(Some(media)),
                    Err(e) if e.code == ErrorCode::NotFound => break,
                    Err(e) => return Err(e),
                }
            }
        }

        // 3. Search by title (+ scored ranking against year & kind)
        let hits = Self::search(query.clone(), 8)?;
        if let Some(hit) = hits.first()
            && let Some(id) = parse_anilist_id(&hit.external_id)
        {
            return fetch_media_detail(
                &cfg,
                LookupId::AniList(id),
                hit.kind,
                query.season,
                query.episode,
                &chain,
            )
            .map(Some);
        }

        Ok(None)
    }
}

export_extension!(AniListScraper);
