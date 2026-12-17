use std::collections::BTreeMap;

use cue_extension_sdk::{
    AirSchedule, ArtworkKind, CreditRole, CustomField, CustomFieldKind, ExtensionGuest,
    IdentityGuest, IdentityQuery, PersonIdentityQuery, PersonLinkPlatform, PersonScraperGuest,
    ScrapeQuery, ScrapedArtwork, ScrapedCredit, ScrapedEpisode, ScrapedMedia, ScrapedPerson,
    ScrapedRating, ScrapedSeason, ScraperGuest, SearchHit, SeriesStatus, export_extension,
    prelude::{
        ErrorCode, ExtensionError, ExternalId, HttpClient, MediaKind, config_or_default, err,
        err_invalid, err_not_found, host, kv_get_json, kv_set_json, language_chain, non_empty,
        non_empty_str, normalize_date, parse_year, score_title_year, today_iso_utc,
    },
};
use serde::{Deserialize, Serialize};

const KV_JWT_KEY: &str = "tvdb_v4_jwt";
const JWT_TTL_MS: i64 = 25 * 24 * 3600 * 1000; // Refresh every 25 days (TVDB tokens valid ~30 days)

#[derive(Debug, Deserialize)]
struct TvdbConfig {
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    pin: String,
    #[serde(default = "default_lang")]
    language: String,
    #[serde(default = "default_order")]
    episode_order: String,
    #[serde(default = "default_base_url")]
    base_url: String,
}

fn default_lang() -> String {
    "zho".to_owned()
}
fn default_order() -> String {
    "official".to_owned()
}
fn default_base_url() -> String {
    "https://api4.thetvdb.com/v4".to_owned()
}

impl Default for TvdbConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            pin: String::new(),
            language: default_lang(),
            episode_order: default_order(),
            base_url: default_base_url(),
        }
    }
}

impl TvdbConfig {
    fn effective_base_url(&self) -> &str {
        let s = self.base_url.trim().trim_end_matches('/');
        if s.is_empty() {
            "https://api4.thetvdb.com/v4"
        } else {
            s
        }
    }

    fn effective_order(&self) -> &str {
        match self.episode_order.trim().to_ascii_lowercase().as_str() {
            "dvd" => "dvd",
            "absolute" => "absolute",
            _ => "default",
        }
    }
}

/// Maps any BCP-47 / ISO-639 tag via Cue host's ICU4X locale resolver into TheTVDB v4's
/// 3-letter language code (preserving TVDB's `"zhtw"` convention for Traditional Chinese).
fn to_tvdb_lang(tag: &str) -> Option<String> {
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("zhtw") {
        return Some("zhtw".to_owned());
    }
    if let Some(loc) = host::resolve_locale(trimmed) {
        if loc.iso639_1.as_deref() == Some("zh") {
            let is_trad = loc.script.as_deref() == Some("Hant")
                || matches!(loc.region.as_deref(), Some("TW" | "HK" | "MO"));
            return Some(if is_trad { "zhtw" } else { "zho" }.to_owned());
        }
        if let Some(t) = loc.iso639_2t { return Some(t); }
    }
    if trimmed.len() == 3 && trimmed.chars().all(|c| c.is_ascii_alphabetic()) {
        return Some(trimmed.to_ascii_lowercase());
    }
    None
}

/// Builds an ordered, deduplicated TheTVDB v4 language preference chain from `query_langs`,
/// resolving `"original"` against `original_lang` when present.
fn tvdb_lang_chain(
    query_langs: &[String],
    default_lang: &str,
    original_lang: Option<&str>,
) -> Vec<String> {
    let raw_chain = language_chain(query_langs, default_lang);
    let mut out: Vec<String> = Vec::new();
    let mut push_unique = |code: String| {
        if !code.is_empty() && !out.iter().any(|c| c.eq_ignore_ascii_case(&code)) {
            out.push(code);
        }
    };
    for tag in raw_chain {
        if tag.eq_ignore_ascii_case("original") {
            if let Some(orig) = original_lang.and_then(to_tvdb_lang) {
                push_unique(orig);
            }
        } else if let Some(code) = to_tvdb_lang(&tag) {
            push_unique(code);
        }
    }
    if out.is_empty() {
        out.push("zho".to_owned());
    }
    if !out.iter().any(|c| c.eq_ignore_ascii_case("eng")) {
        out.push("eng".to_owned());
    }
    out
}

#[derive(Debug, Serialize, Deserialize)]
struct CachedJwt {
    token: String,
    key_fingerprint: String,
    expires_at_ms: i64,
}

#[derive(Serialize)]
struct LoginReq<'a> {
    apikey: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pin: Option<&'a str>,
}

#[derive(Deserialize)]
struct ApiEnvelope<T> {
    data: Option<T>,
}

#[derive(Deserialize)]
struct LoginData {
    token: String,
}

fn load_config_strict() -> Result<TvdbConfig, ExtensionError> {
    let raw = host::get_config();
    let cfg: TvdbConfig = if raw.trim().is_empty() {
        TvdbConfig::default()
    } else {
        serde_json::from_str(&raw)
            .map_err(|e| err_invalid(format!("TheTVDB config JSON invalid: {e}")))?
    };
    if cfg.api_key.trim().is_empty() {
        return Err(err(
            ErrorCode::AuthRequired,
            "TheTVDB v4 API key is not configured",
        ));
    }
    Ok(cfg)
}

fn key_fingerprint(cfg: &TvdbConfig) -> String {
    format!(
        "{}|{}|{}",
        cfg.effective_base_url(),
        cfg.api_key.trim(),
        cfg.pin.trim()
    )
}

fn login_and_cache(cfg: &TvdbConfig) -> Result<String, ExtensionError> {
    let client = HttpClient::builder()
        .base_url(cfg.effective_base_url())
        .default_header("Accept", "application/json")
        .default_timeout_ms(15_000)
        .build();
    let pin = cfg.pin.trim();
    let body = LoginReq {
        apikey: cfg.api_key.trim(),
        pin: (!pin.is_empty()).then_some(pin),
    };
    let env: ApiEnvelope<LoginData> = client
        .post("/login")
        .json(&body)
        .send_checked_json("TheTVDB login")?;
    let token = env
        .data
        .map(|d| d.token)
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| err(ErrorCode::AuthRequired, "TheTVDB login returned empty token"))?;

    let now = host::now_ms();
    let _ = kv_set_json(
        KV_JWT_KEY,
        &CachedJwt {
            token: token.clone(),
            key_fingerprint: key_fingerprint(cfg),
            expires_at_ms: now.saturating_add(JWT_TTL_MS),
        },
    );
    Ok(token)
}

fn ensure_jwt(cfg: &TvdbConfig, force_refresh: bool) -> Result<String, ExtensionError> {
    let fp = key_fingerprint(cfg);
    let now = host::now_ms();
    if !force_refresh
        && let Some(cached) = kv_get_json::<CachedJwt>(KV_JWT_KEY)
        && cached.key_fingerprint == fp
        && cached.expires_at_ms > now
        && !cached.token.trim().is_empty()
    {
        return Ok(cached.token);
    }
    login_and_cache(cfg)
}

fn tvdb_get<T: serde::de::DeserializeOwned>(
    cfg: &TvdbConfig,
    path: &str,
    params: &[(&str, String)],
) -> Result<T, ExtensionError> {
    let full_url = format!(
        "{}/{}",
        cfg.effective_base_url(),
        path.trim_start_matches('/')
    );
    for attempt in 0..2 {
        let token = ensure_jwt(cfg, attempt == 1)?;
        let client = HttpClient::builder()
            .base_url(cfg.effective_base_url())
            .default_header("Accept", "application/json")
            .default_header("Authorization", format!("Bearer {token}"))
            .default_timeout_ms(15_000)
            .build();
        let mut req = client.get(path);
        if !params.is_empty() {
            req = req.query(params);
        }
        let resp = req.send()?;
        if resp.status == 401 && attempt == 0 {
            continue;
        }
        if resp.status == 401 {
            return Err(err(
                ErrorCode::AuthRequired,
                "TheTVDB authentication failed (401)",
            ));
        }
        if resp.status == 404 {
            return Err(err_not_found(format!("TheTVDB not found: {path}")));
        }
        if resp.status == 429 {
            host::report_rate_limit(&full_url, "TheTVDB HTTP 429 rate limited");
            return Err(err(
                ErrorCode::RateLimited,
                "TheTVDB rate limit exceeded (429)",
            ));
        }
        if !(200..300).contains(&resp.status) {
            return Err(err(
                ErrorCode::Network,
                format!("TheTVDB HTTP {} on {path}", resp.status),
            ));
        }
        let env: ApiEnvelope<T> = serde_json::from_slice(&resp.body).map_err(|e| {
            err(
                ErrorCode::Network,
                format!("TheTVDB JSON parse error on {path}: {e}"),
            )
        })?;
        return env
            .data
            .ok_or_else(|| err_not_found(format!("TheTVDB returned empty data on {path}")));
    }
    Err(err(
        ErrorCode::AuthRequired,
        "TheTVDB token refresh failed",
    ))
}

// ---------------------------------------------------------------------------
// Utility Helpers
// ---------------------------------------------------------------------------

fn parse_tvdb_id(raw: &str) -> Option<u64> {
    raw.trim()
        .trim_start_matches("tvdb:")
        .trim_start_matches("series-")
        .trim_start_matches("movie-")
        .parse::<u64>()
        .ok()
}

fn map_tvdb_status(name: Option<&str>) -> SeriesStatus {
    match name.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("continuing") => SeriesStatus::Airing,
        Some("upcoming") => SeriesStatus::Planned,
        Some("ended") => SeriesStatus::Ended,
        Some("canceled") | Some("cancelled") => SeriesStatus::Canceled,
        Some("in production") => SeriesStatus::InProduction,
        _ => SeriesStatus::Unknown,
    }
}

fn normalize_original_language(raw: &str) -> Option<String> {
    if let Some(iso1) = host::resolve_locale(raw).and_then(|l| l.iso639_1) {
        return Some(iso1);
    }
    let t = raw.trim().to_ascii_lowercase();
    (!t.is_empty()).then_some(t)
}

fn normalize_country_3_to_2(c: &str) -> String {
    match c.trim().to_ascii_lowercase().as_str() {
        "chn" => "CN".to_owned(),
        "usa" => "US".to_owned(),
        "jpn" => "JP".to_owned(),
        "kor" => "KR".to_owned(),
        "gbr" => "GB".to_owned(),
        "hkg" => "HK".to_owned(),
        "twn" => "TW".to_owned(),
        "fra" => "FR".to_owned(),
        "deu" => "DE".to_owned(),
        "can" => "CA".to_owned(),
        "aus" => "AU".to_owned(),
        "esp" => "ES".to_owned(),
        "ita" => "IT".to_owned(),
        "rus" => "RU".to_owned(),
        "ind" => "IN".to_owned(),
        "tha" => "TH".to_owned(),
        "sgp" => "SG".to_owned(),
        other => other.to_ascii_uppercase(),
    }
}

// ---------------------------------------------------------------------------
// TheTVDB v4 DTOs
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct TvdbSearchItem {
    tvdb_id: Option<String>,
    #[serde(rename = "type")]
    item_type: Option<String>,
    name: Option<String>,
    year: Option<String>,
    image_url: Option<String>,
    #[serde(default)]
    translations: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RemoteIdResult {
    series: Option<RemoteRef>,
    movie: Option<RemoteRef>,
    people: Option<RemoteRef>,
}

#[derive(Deserialize)]
struct RemoteRef {
    id: u64,
}

#[derive(Deserialize)]
struct TvdbStatusObj {
    name: Option<String>,
}

#[derive(Deserialize)]
struct TvdbNamed {
    name: Option<String>,
}

#[derive(Deserialize)]
struct TvdbRemoteId {
    id: String,
    #[serde(rename = "sourceName")]
    source_name: Option<String>,
}

#[derive(Deserialize)]
struct TvdbAirsDays {
    #[serde(default)]
    monday: bool,
    #[serde(default)]
    tuesday: bool,
    #[serde(default)]
    wednesday: bool,
    #[serde(default)]
    thursday: bool,
    #[serde(default)]
    friday: bool,
    #[serde(default)]
    saturday: bool,
    #[serde(default)]
    sunday: bool,
}

#[derive(Deserialize)]
struct TvdbArtwork {
    image: Option<String>,
    #[serde(rename = "type")]
    art_type: Option<u32>,
    language: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    score: f64,
}

#[derive(Deserialize)]
struct TvdbCharacter {
    #[serde(rename = "peopleId")]
    people_id: Option<u64>,
    #[serde(rename = "personName")]
    person_name: Option<String>,
    name: Option<String>,
    #[serde(rename = "peopleType")]
    people_type: Option<String>,
    #[serde(rename = "personImgURL")]
    person_img_url: Option<String>,
}

#[derive(Deserialize)]
struct TvdbTranslation {
    language: Option<String>,
    name: Option<String>,
    overview: Option<String>,
}

#[derive(Deserialize)]
struct TvdbTranslationsWrap {
    #[serde(rename = "nameTranslations", default)]
    name_translations: Vec<TvdbTranslation>,
    #[serde(rename = "overviewTranslations", default)]
    overview_translations: Vec<TvdbTranslation>,
}

#[derive(Deserialize)]
struct TvdbSeasonBase {
    number: i32,
    name: Option<String>,
    image: Option<String>,
    #[serde(rename = "type")]
    season_type: Option<TvdbSeasonType>,
}

#[derive(Deserialize)]
struct TvdbSeasonType {
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct TvdbSeriesExtended {
    id: u64,
    name: Option<String>,
    overview: Option<String>,
    #[serde(rename = "firstAired")]
    first_aired: Option<String>,
    #[serde(rename = "lastAired")]
    last_aired: Option<String>,
    #[serde(rename = "nextAired")]
    next_aired: Option<String>,
    #[serde(rename = "averageRuntime")]
    average_runtime: Option<i64>,
    score: Option<f64>,
    image: Option<String>,
    #[serde(rename = "originalCountry")]
    original_country: Option<String>,
    #[serde(rename = "originalLanguage")]
    original_language: Option<String>,
    status: Option<TvdbStatusObj>,
    #[serde(rename = "airsDays")]
    airs_days: Option<TvdbAirsDays>,
    #[serde(rename = "airsTime")]
    airs_time: Option<String>,
    #[serde(rename = "originalNetwork")]
    original_network: Option<TvdbNamed>,
    #[serde(default)]
    genres: Vec<TvdbNamed>,
    #[serde(rename = "remoteIds", default)]
    remote_ids: Vec<TvdbRemoteId>,
    #[serde(default)]
    artworks: Vec<TvdbArtwork>,
    #[serde(default)]
    characters: Vec<TvdbCharacter>,
    #[serde(default)]
    seasons: Vec<TvdbSeasonBase>,
    translations: Option<TvdbTranslationsWrap>,
}

#[derive(Deserialize)]
struct TvdbEpisodesData {
    #[serde(default)]
    episodes: Vec<TvdbEpisode>,
}

#[derive(Deserialize)]
struct TvdbEpisode {
    #[serde(rename = "seasonNumber", default)]
    season_number: i32,
    #[serde(default)]
    number: i32,
    #[serde(rename = "absoluteNumber")]
    absolute_number: Option<i32>,
    name: Option<String>,
    overview: Option<String>,
    aired: Option<String>,
    runtime: Option<i64>,
    image: Option<String>,
    #[serde(rename = "linkedMovie")]
    linked_movie: Option<u64>,
    #[serde(rename = "airsBeforeSeason")]
    airs_before_season: Option<i32>,
    #[serde(rename = "airsBeforeEpisode")]
    airs_before_episode: Option<i32>,
    #[serde(rename = "airsAfterSeason")]
    airs_after_season: Option<i32>,
}

#[derive(Deserialize)]
struct TvdbMovieExtended {
    id: u64,
    name: Option<String>,
    overview: Option<String>,
    year: Option<String>,
    #[serde(rename = "first_release")]
    first_release: Option<TvdbReleaseDate>,
    runtime: Option<i64>,
    score: Option<f64>,
    image: Option<String>,
    #[serde(rename = "originalCountry")]
    original_country: Option<String>,
    #[serde(rename = "originalLanguage")]
    original_language: Option<String>,
    #[serde(default)]
    genres: Vec<TvdbNamed>,
    #[serde(rename = "remoteIds", default)]
    remote_ids: Vec<TvdbRemoteId>,
    #[serde(default)]
    artworks: Vec<TvdbArtwork>,
    #[serde(default)]
    characters: Vec<TvdbCharacter>,
    translations: Option<TvdbTranslationsWrap>,
}

#[derive(Deserialize)]
struct TvdbReleaseDate {
    date: Option<String>,
}

// ---------------------------------------------------------------------------
// Converters & Fetchers
// ---------------------------------------------------------------------------

fn extract_remote_ids(tvdb_id: u64, remote_ids: &[TvdbRemoteId]) -> Vec<ExternalId> {
    let mut out = vec![ExternalId {
        namespace: "tvdb".to_owned(),
        value: tvdb_id.to_string(),
    }];
    for r in remote_ids {
        let val = r.id.trim();
        if val.is_empty() {
            continue;
        }
        let src = r
            .source_name
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let ns = if src.contains("imdb") || val.starts_with("tt") {
            Some("imdb")
        } else if src.contains("themoviedb") || src.contains("tmdb") {
            Some("tmdb")
        } else {
            None
        };
        if let Some(ns) = ns
            && !out.iter().any(|e| e.namespace == ns)
        {
            out.push(ExternalId {
                namespace: ns.to_owned(),
                value: val.to_owned(),
            });
        }
    }
    out
}

fn select_artwork(
    artworks: &[TvdbArtwork],
    art_types: &[u32],
    tvdb_langs: &[String],
) -> Option<String> {
    artworks
        .iter()
        .filter(|a| a.art_type.is_some_and(|t| art_types.contains(&t)))
        .filter_map(|a| {
            let url = a.image.as_deref()?.trim();
            if url.is_empty() {
                return None;
            }
            let lang_rank = match a.language.as_deref() {
                Some(l) => {
                    if let Some(pos) = tvdb_langs.iter().position(|p| p.eq_ignore_ascii_case(l)) {
                        tvdb_langs.len() + 2 - pos
                    } else {
                        0
                    }
                }
                None => 1,
            };
            Some(((lang_rank, (a.score * 100.0) as i64), url.to_owned()))
        })
        .max_by_key(|(k, _)| *k)
        .map(|(_, url)| url)
}

fn collect_tvdb_artworks(
    artworks: &[TvdbArtwork],
    poster_types: &[u32],
    backdrop_types: &[u32],
    logo_types: &[u32],
    fallback_poster: Option<&str>,
    tvdb_langs: &[String],
) -> Vec<ScrapedArtwork> {
    let mut out: Vec<ScrapedArtwork> = Vec::new();
    let mut push_unique = |item: ScrapedArtwork| {
        if !out.iter().any(|e| e.kind == item.kind && e.url == item.url) {
            out.push(item);
        }
    };

    let lang_rank_for = |lang: Option<&str>, prefer_clean: bool| -> usize {
        match lang {
            None => {
                if prefer_clean {
                    tvdb_langs.len() + 3
                } else {
                    1
                }
            }
            Some(l) => {
                if let Some(pos) = tvdb_langs.iter().position(|p| p.eq_ignore_ascii_case(l)) {
                    tvdb_langs.len() + 2 - pos
                } else {
                    0
                }
            }
        }
    };

    for (kind, types, limit, prefer_clean) in [
        (ArtworkKind::Backdrop, backdrop_types, 8usize, true),
        (ArtworkKind::Poster, poster_types, 6usize, false),
        (ArtworkKind::Logo, logo_types, 4usize, false),
    ] {
        let mut filtered: Vec<&TvdbArtwork> = artworks
            .iter()
            .filter(|a| a.art_type.is_some_and(|t| types.contains(&t)))
            .filter(|a| a.image.as_deref().is_some_and(|u| !u.trim().is_empty()))
            .collect();
        filtered.sort_by(|a, b| {
            let ka = (
                lang_rank_for(a.language.as_deref(), prefer_clean),
                a.width.unwrap_or(0),
                (a.score * 100.0) as i64,
            );
            let kb = (
                lang_rank_for(b.language.as_deref(), prefer_clean),
                b.width.unwrap_or(0),
                (b.score * 100.0) as i64,
            );
            kb.cmp(&ka)
        });
        for art in filtered.into_iter().take(limit) {
            if let Some(url) = art.image.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                push_unique(ScrapedArtwork {
                    kind,
                    url: url.to_owned(),
                    width: art.width.filter(|&w| w > 0),
                    height: art.height.filter(|&h| h > 0),
                    language: art.language.clone().filter(|s| !s.trim().is_empty()),
                    score: Some(art.score),
                    fetch_auth: None,
                });
            }
        }
    }

    if let Some(url) = fallback_poster.map(str::trim).filter(|s| !s.is_empty()) {
        push_unique(ScrapedArtwork {
            kind: ArtworkKind::Poster,
            url: url.to_owned(),
            width: None,
            height: None,
            language: None,
            score: None,
            fetch_auth: None,
        });
    }

    out
}

fn pick_translation(
    translations: Option<&TvdbTranslationsWrap>,
    tvdb_langs: &[String],
) -> (Option<String>, Option<String>) {
    let Some(tr) = translations else {
        return (None, None);
    };
    let find_in = |list: &[TvdbTranslation], extract: fn(&TvdbTranslation) -> Option<&str>| {
        for pref in tvdb_langs {
            if let Some(val) = list
                .iter()
                .find(|t| {
                    t.language
                        .as_deref()
                        .is_some_and(|l| l.eq_ignore_ascii_case(pref))
                })
                .and_then(extract)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(val.to_owned());
            }
        }
        None
    };
    (
        find_in(&tr.name_translations, |t| t.name.as_deref()),
        find_in(&tr.overview_translations, |t| t.overview.as_deref()),
    )
}

fn map_people_type(raw: Option<&str>) -> CreditRole {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("director") => CreditRole::Director,
        Some("writer") => CreditRole::Writer,
        Some("creator") | Some("showrunner") => CreditRole::Creator,
        Some("producer") | Some("executive producer") => CreditRole::Producer,
        Some("voice") | Some("voice actor") => CreditRole::VoiceActor,
        Some("composer") | Some("music") => CreditRole::Composer,
        Some("cinematographer") | Some("director of photography") => CreditRole::Cinematographer,
        Some("editor") => CreditRole::Editor,
        _ => CreditRole::Actor,
    }
}

fn extract_credits(characters: Vec<TvdbCharacter>) -> Vec<ScrapedCredit> {
    characters
        .into_iter()
        .filter_map(|c| {
            let person = non_empty(c.person_name)?;
            let role = map_people_type(c.people_type.as_deref());
            Some(ScrapedCredit {
                name: person,
                role,
                character: non_empty(c.name),
                original_name: None,
                external_ids: c.people_id.filter(|id| *id > 0).map(|id| ExternalId {
                    namespace: "tvdb".into(),
                    value: id.to_string(),
                }).into_iter().collect(),
                profile_url: non_empty(c.person_img_url),
                profile_fetch_auth: None,
            })
        })
        .take(25)
        .collect()
}

fn fetch_all_episodes(
    cfg: &TvdbConfig,
    series_id: u64,
    tvdb_langs: &[String],
) -> Result<Vec<TvdbEpisode>, ExtensionError> {
    let order = cfg.effective_order();

    // Probe the ordered language fallback chain on page 0 until one succeeds,
    // then fall back to the untranslated base order endpoint.
    let mut chosen_path: Option<String> = None;
    let mut all = Vec::new();
    let mut first_page_len = 0usize;

    for lang in tvdb_langs {
        let candidate = format!("/series/{series_id}/episodes/{order}/{lang}");
        match tvdb_get::<TvdbEpisodesData>(cfg, &candidate, &[("page", "0".to_owned())]) {
            Ok(data) if !data.episodes.is_empty() => {
                first_page_len = data.episodes.len();
                all.extend(data.episodes);
                chosen_path = Some(candidate);
                break;
            }
            Ok(_) => continue,
            Err(e) if e.code == ErrorCode::NotFound => continue,
            Err(_) => break,
        }
    }

    if chosen_path.is_none() {
        let base = format!("/series/{series_id}/episodes/{order}");
        if let Ok(data) = tvdb_get::<TvdbEpisodesData>(cfg, &base, &[("page", "0".to_owned())]) {
            first_page_len = data.episodes.len();
            all.extend(data.episodes);
            chosen_path = Some(base);
        }
    }

    if let Some(path) = chosen_path
        && first_page_len >= 500
    {
        for page in 1..8 {
            match tvdb_get::<TvdbEpisodesData>(cfg, &path, &[("page", page.to_string())]) {
                Ok(data) => {
                    let count = data.episodes.len();
                    all.extend(data.episodes);
                    if count < 500 {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }
    Ok(all)
}

fn resolve_linked_movie_ids(cfg: &TvdbConfig, movie_id: u64) -> Vec<ExternalId> {
    let cache_key = format!("linked_movie_ids:{movie_id}");
    if let Some(cached) = kv_get_json::<Vec<(String, String)>>(&cache_key) {
        return cached
            .into_iter()
            .map(|(namespace, value)| ExternalId { namespace, value })
            .collect();
    }
    let ids = match tvdb_get::<TvdbMovieExtended>(
        cfg,
        &format!("/movies/{movie_id}/extended"),
        &[("short", "true".to_owned())],
    ) {
        Ok(movie) => extract_remote_ids(movie.id, &movie.remote_ids),
        Err(_) => vec![ExternalId {
            namespace: "tvdb".to_owned(),
            value: movie_id.to_string(),
        }],
    };
    let pairs: Vec<(String, String)> = ids
        .iter()
        .map(|id| (id.namespace.clone(), id.value.clone()))
        .collect();
    let _ = kv_set_json(&cache_key, &pairs);
    ids
}

fn group_episodes_into_seasons(
    cfg: &TvdbConfig,
    series: &TvdbSeriesExtended,
    episodes: Vec<TvdbEpisode>,
) -> Vec<ScrapedSeason> {
    let mut season_meta_map: BTreeMap<i32, (Option<String>, Option<String>)> = BTreeMap::new();
    for s in &series.seasons {
        let is_official = s
            .season_type
            .as_ref()
            .and_then(|t| t.kind.as_deref())
            .is_none_or(|k| k.eq_ignore_ascii_case("official") || k.eq_ignore_ascii_case("default"));
        if is_official || !season_meta_map.contains_key(&s.number) {
            season_meta_map.insert(
                s.number,
                (non_empty(s.name.clone()), non_empty(s.image.clone())),
            );
        }
    }

    let mut grouped: BTreeMap<i32, Vec<ScrapedEpisode>> = BTreeMap::new();
    for ep in episodes {
        let linked_movie_ids = if ep.season_number == 0 {
            ep.linked_movie
                .filter(|&mid| mid > 0)
                .map(|mid| resolve_linked_movie_ids(cfg, mid))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let se = ScrapedEpisode {
            season_number: ep.season_number,
            episode_number: ep.number,
            absolute_number: ep.absolute_number,
            title: non_empty(ep.name).unwrap_or_else(|| format!("Episode {}", ep.number)),
            plot: non_empty(ep.overview),
            premiered: ep.aired.as_deref().and_then(normalize_date),
            runtime_seconds: ep.runtime.filter(|&m| m > 0).map(|m| m * 60),
            rating: None,
            still_url: non_empty(ep.image),
            still_fetch_auth: None,
            custom_fields: Vec::new(),
            linked_movie_ids,
            airs_before_season: ep.airs_before_season,
            airs_before_episode: ep.airs_before_episode,
            airs_after_season: ep.airs_after_season,
        };
        grouped.entry(ep.season_number).or_default().push(se);
    }

    let mut seasons = Vec::new();
    for (sn, mut eps) in grouped {
        eps.sort_by_key(|e| e.episode_number);
        let first_air = eps
            .iter()
            .filter_map(|e| e.premiered.as_deref())
            .min()
            .map(ToOwned::to_owned);
        let (title_opt, poster_opt) = season_meta_map.remove(&sn).unwrap_or((None, None));
        let count = eps.len() as u32;
        seasons.push(ScrapedSeason {
            season_number: sn,
            title: title_opt.unwrap_or_else(|| {
                if sn == 0 {
                    "Specials".to_owned()
                } else {
                    format!("Season {sn}")
                }
            }),
            plot: None,
            premiered: first_air,
            expected_episode_count: Some(count),
            poster_url: poster_opt,
            poster_fetch_auth: None,
            episodes: eps,
            custom_fields: Vec::new(),
        });
    }
    seasons
}

fn fetch_series_detail(
    cfg: &TvdbConfig,
    series_id: u64,
    season_num: Option<i32>,
    episode_num: Option<i32>,
    query_langs: &[String],
) -> Result<ScrapedMedia, ExtensionError> {
    let detail: TvdbSeriesExtended = tvdb_get(
        cfg,
        &format!("/series/{series_id}/extended"),
        &[
            ("meta", "translations".to_owned()),
            ("short", "false".to_owned()),
        ],
    )?;
    let tvdb_langs = tvdb_lang_chain(
        query_langs,
        &cfg.language,
        detail.original_language.as_deref(),
    );
    let episodes = fetch_all_episodes(cfg, series_id, &tvdb_langs).unwrap_or_default();
    let seasons = group_episodes_into_seasons(cfg, &detail, episodes);

    let (tr_title, tr_plot) = pick_translation(detail.translations.as_ref(), &tvdb_langs);
    let title = tr_title
        .or_else(|| non_empty(detail.name.clone()))
        .unwrap_or_else(|| format!("Series {series_id}"));
    let original_title = non_empty(detail.name.clone());
    let plot = tr_plot.or_else(|| non_empty(detail.overview.clone()));
    let premiered = detail.first_aired.as_deref().and_then(normalize_date);
    let release_year = premiered
        .as_deref()
        .and_then(parse_year)
        .or_else(|| detail.first_aired.as_deref().and_then(parse_year));

    let today = today_iso_utc();
    let mut derived_last: Option<String> = None;
    let mut derived_next: Option<String> = None;
    for s in &seasons {
        if s.season_number <= 0 {
            continue;
        }
        for e in &s.episodes {
            if let Some(air) = e.premiered.as_deref() {
                if air <= today.as_str() {
                    if derived_last.as_deref().is_none_or(|cur| air > cur) {
                        derived_last = Some(air.to_owned());
                    }
                } else if derived_next.as_deref().is_none_or(|cur| air < cur) {
                    derived_next = Some(air.to_owned());
                }
            }
        }
    }
    let last_aired_date = detail
        .last_aired
        .as_deref()
        .and_then(normalize_date)
        .or(derived_last);
    let next_air_date = detail
        .next_aired
        .as_deref()
        .and_then(normalize_date)
        .or(derived_next);

    let air_schedule = detail.airs_days.as_ref().and_then(|days| {
        let mut weekdays = Vec::new();
        if days.monday {
            weekdays.push(1);
        }
        if days.tuesday {
            weekdays.push(2);
        }
        if days.wednesday {
            weekdays.push(3);
        }
        if days.thursday {
            weekdays.push(4);
        }
        if days.friday {
            weekdays.push(5);
        }
        if days.saturday {
            weekdays.push(6);
        }
        if days.sunday {
            weekdays.push(7);
        }
        let time = non_empty(detail.airs_time.clone());
        if weekdays.is_empty() && time.is_none() {
            None
        } else {
            Some(AirSchedule {
                weekdays,
                time,
                timezone: None,
            })
        }
    });

    let regular_seasons: Vec<&ScrapedSeason> =
        seasons.iter().filter(|s| s.season_number > 0).collect();
    let total_seasons = (!regular_seasons.is_empty()).then_some(regular_seasons.len() as u32);
    let total_episodes = (!regular_seasons.is_empty())
        .then(|| regular_seasons.iter().map(|s| s.episodes.len() as u32).sum());

    let poster_url = select_artwork(&detail.artworks, &[2], &tvdb_langs)
        .or_else(|| non_empty(detail.image.clone()));
    let backdrop_url = select_artwork(&detail.artworks, &[3], &tvdb_langs);
    let logo_url = select_artwork(&detail.artworks, &[23, 25], &tvdb_langs);
    let artworks = collect_tvdb_artworks(
        &detail.artworks,
        &[2],
        &[3],
        &[23, 25],
        detail.image.as_deref(),
        &tvdb_langs,
    );

    let mut custom_fields = Vec::new();
    if let Some(net) = detail
        .original_network
        .as_ref()
        .and_then(|n| non_empty(n.name.clone()))
    {
        custom_fields.push(CustomField {
            key: "networks".to_owned(),
            label: None,
            value: net,
            kind: Some(CustomFieldKind::Text),
        });
    }
    if let Some(status_name) = detail
        .status
        .as_ref()
        .and_then(|s| non_empty(s.name.clone()))
    {
        custom_fields.push(CustomField {
            key: "tvdb_status".to_owned(),
            label: None,
            value: status_name,
            kind: Some(CustomFieldKind::Badge),
        });
    }
    custom_fields.push(CustomField {
        key: "episode_order".to_owned(),
        label: None,
        value: cfg.episode_order.clone(),
        kind: Some(CustomFieldKind::Badge),
    });
    if let Some(score) = detail.score.filter(|&v| v > 0.0) {
        custom_fields.push(CustomField {
            key: "tvdb_score".to_owned(),
            label: None,
            value: format!("{score:.0}"),
            kind: Some(CustomFieldKind::Number),
        });
    }

    let active_season =
        season_num.and_then(|sn| seasons.iter().find(|s| s.season_number == sn).cloned());
    let active_episode = match (season_num, episode_num) {
        (Some(_sn), Some(en)) => active_season
            .as_ref()
            .and_then(|s| s.episodes.iter().find(|e| e.episode_number == en).cloned()),
        _ => None,
    };

    let countries = detail
        .original_country
        .as_deref()
        .map(normalize_country_3_to_2)
        .filter(|s| !s.is_empty())
        .into_iter()
        .collect();
    let original_language = detail
        .original_language
        .as_deref()
        .and_then(normalize_original_language);

    Ok(ScrapedMedia {
        kind: MediaKind::Tv,
        primary_external_id: detail.id.to_string(),
        title,
        original_title,
        plot,
        outline: None,
        tagline: None,
        release_year,
        premiered,
        runtime_seconds: detail.average_runtime.filter(|&m| m > 0).map(|m| m * 60),
        content_rating: None,
        genres: detail
            .genres
            .into_iter()
            .filter_map(|g| non_empty(g.name))
            .collect(),
        tags: Vec::new(),
        countries,
        original_language,
        studios: detail
            .original_network
            .and_then(|n| non_empty(n.name))
            .into_iter()
            .collect(),
        ratings: Vec::new(),
        external_ids: extract_remote_ids(detail.id, &detail.remote_ids),
        credits: extract_credits(detail.characters),
        poster_url,
        backdrop_url,
        logo_url,
        artworks,
        status: Some(map_tvdb_status(
            detail.status.as_ref().and_then(|s| s.name.as_deref()),
        )),
        total_seasons,
        total_episodes,
        last_aired_date,
        next_air_date,
        air_schedule,
        seasons,
        season: active_season,
        episode: active_episode,
        custom_fields,
    })
}

fn fetch_movie_detail(
    cfg: &TvdbConfig,
    movie_id: u64,
    query_langs: &[String],
) -> Result<ScrapedMedia, ExtensionError> {
    let detail: TvdbMovieExtended = tvdb_get(
        cfg,
        &format!("/movies/{movie_id}/extended"),
        &[
            ("meta", "translations".to_owned()),
            ("short", "false".to_owned()),
        ],
    )?;
    let tvdb_langs = tvdb_lang_chain(
        query_langs,
        &cfg.language,
        detail.original_language.as_deref(),
    );
    let (tr_title, tr_plot) = pick_translation(detail.translations.as_ref(), &tvdb_langs);
    let title = tr_title
        .or_else(|| non_empty(detail.name.clone()))
        .unwrap_or_else(|| format!("Movie {movie_id}"));
    let premiered = detail
        .first_release
        .as_ref()
        .and_then(|r| r.date.as_deref())
        .and_then(normalize_date);
    let release_year = detail
        .year
        .as_deref()
        .and_then(parse_year)
        .or_else(|| premiered.as_deref().and_then(parse_year));
    let poster_url = select_artwork(&detail.artworks, &[14], &tvdb_langs)
        .or_else(|| non_empty(detail.image.clone()));
    let backdrop_url = select_artwork(&detail.artworks, &[15], &tvdb_langs);
    let logo_url = select_artwork(&detail.artworks, &[24, 25], &tvdb_langs);
    let artworks = collect_tvdb_artworks(
        &detail.artworks,
        &[14],
        &[15],
        &[24, 25],
        detail.image.as_deref(),
        &tvdb_langs,
    );

    Ok(ScrapedMedia {
        kind: MediaKind::Movie,
        primary_external_id: detail.id.to_string(),
        title,
        original_title: non_empty(detail.name),
        plot: tr_plot.or_else(|| non_empty(detail.overview)),
        outline: None,
        tagline: None,
        release_year,
        premiered,
        runtime_seconds: detail.runtime.filter(|&m| m > 0).map(|m| m * 60),
        content_rating: None,
        genres: detail
            .genres
            .into_iter()
            .filter_map(|g| non_empty(g.name))
            .collect(),
        tags: Vec::new(),
        countries: detail
            .original_country
            .as_deref()
            .map(normalize_country_3_to_2)
            .filter(|s| !s.is_empty())
            .into_iter()
            .collect(),
        original_language: detail
            .original_language
            .as_deref()
            .and_then(normalize_original_language),
        studios: Vec::new(),
        ratings: detail
            .score
            .filter(|&v| v > 0.0 && v <= 10.0)
            .map(|v| {
                vec![ScrapedRating {
                    provider: "tvdb".to_owned(),
                    value: (v * 10.0).round() / 10.0,
                    max_value: Some(10.0),
                    vote_count: None,
                }]
            })
            .unwrap_or_default(),
        external_ids: extract_remote_ids(detail.id, &detail.remote_ids),
        credits: extract_credits(detail.characters),
        poster_url,
        backdrop_url,
        logo_url,
        artworks,
        status: None,
        total_seasons: None,
        total_episodes: None,
        last_aired_date: None,
        next_air_date: None,
        air_schedule: None,
        seasons: Vec::new(),
        season: None,
        episode: None,
        custom_fields: Vec::new(),
    })
}

fn find_by_remote_id(
    cfg: &TvdbConfig,
    remote_id: &str,
    preferred_kind: MediaKind,
) -> Result<Option<(MediaKind, u64)>, ExtensionError> {
    let items: Vec<RemoteIdResult> =
        tvdb_get(cfg, &format!("/search/remoteid/{remote_id}"), &[])?;
    for item in &items {
        if preferred_kind == MediaKind::Tv
            && let Some(s) = &item.series
        {
            return Ok(Some((MediaKind::Tv, s.id)));
        }
        if preferred_kind == MediaKind::Movie
            && let Some(m) = &item.movie
        {
            return Ok(Some((MediaKind::Movie, m.id)));
        }
    }
    for item in &items {
        if let Some(s) = &item.series {
            return Ok(Some((MediaKind::Tv, s.id)));
        }
        if let Some(m) = &item.movie {
            return Ok(Some((MediaKind::Movie, m.id)));
        }
    }
    Ok(None)
}

struct TheTvdbScraper;

impl ExtensionGuest for TheTvdbScraper {
    fn health() -> Result<String, ExtensionError> {
        let cfg = load_config_strict()?;
        let _token = login_and_cache(&cfg)?;
        Ok("ok (TheTVDB v4 JWT authenticated)".to_owned())
    }
}

impl ScraperGuest for TheTvdbScraper {
    fn search(query: ScrapeQuery, limit: u32) -> Result<Vec<SearchHit>, ExtensionError> {
        let cfg = load_config_strict()?;
        let title = query.title.trim();
        if title.is_empty() {
            return Ok(Vec::new());
        }
        let tvdb_langs = tvdb_lang_chain(&query.languages, &cfg.language, None);
        let kind_str = match query.kind {
            MediaKind::Tv => "series",
            MediaKind::Movie => "movie",
        };
        let mut params = vec![
            ("query", title.to_owned()),
            ("type", kind_str.to_owned()),
            ("limit", limit.clamp(1, 25).to_string()),
        ];
        if let Some(y) = query.year {
            params.push(("year", y.to_string()));
        }
        let items: Vec<TvdbSearchItem> = tvdb_get(&cfg, "/search", &params)?;
        let mut out = Vec::new();
        for item in items.into_iter().take(limit.clamp(1, 25) as usize) {
            let Some(ext_id) = item.tvdb_id.as_deref().and_then(parse_tvdb_id) else {
                continue;
            };
            let localized = tvdb_langs.iter().find_map(|lang| {
                item.translations
                    .get(lang)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            });
            let orig = non_empty(item.name);
            let name = localized
                .or_else(|| orig.clone())
                .unwrap_or_else(|| ext_id.to_string());
            let release_year = item.year.as_deref().and_then(parse_year);
            let score = score_title_year(title, query.year, &name, orig.as_deref(), release_year);
            let kind = match item.item_type.as_deref() {
                Some("movie") => MediaKind::Movie,
                _ => MediaKind::Tv,
            };
            out.push(SearchHit {
                external_id: ext_id.to_string(),
                kind,
                title: name,
                original_title: orig,
                release_year,
                poster_url: non_empty(item.image_url),
                score,
            });
        }
        out.sort_by(|a, b| b.score.total_cmp(&a.score));
        Ok(out)
    }

    fn get_details(
        external_id: String,
        kind: MediaKind,
        season: Option<i32>,
        episode: Option<i32>,
        languages: Vec<String>,
    ) -> Result<ScrapedMedia, ExtensionError> {
        let cfg = load_config_strict()?;
        let id = parse_tvdb_id(&external_id)
            .ok_or_else(|| err_invalid(format!("Invalid TheTVDB ID: {external_id}")))?;
        match kind {
            MediaKind::Tv => fetch_series_detail(&cfg, id, season, episode, &languages),
            MediaKind::Movie => fetch_movie_detail(&cfg, id, &languages),
        }
    }

    fn get_season_episodes(
        external_id: String,
        season_number: i32,
        languages: Vec<String>,
    ) -> Result<ScrapedSeason, ExtensionError> {
        let cfg = load_config_strict()?;
        let id = parse_tvdb_id(&external_id)
            .ok_or_else(|| err_invalid(format!("Invalid TheTVDB ID: {external_id}")))?;
        let media = fetch_series_detail(&cfg, id, Some(season_number), None, &languages)?;
        media
            .seasons
            .into_iter()
            .find(|s| s.season_number == season_number)
            .ok_or_else(|| {
                err_not_found(format!(
                    "TheTVDB series {id} has no season {season_number}"
                ))
            })
    }

    fn scrape(query: ScrapeQuery) -> Result<Option<ScrapedMedia>, ExtensionError> {
        let cfg: TvdbConfig = config_or_default();
        if cfg.api_key.trim().is_empty() {
            return Err(err(
                ErrorCode::AuthRequired,
                "TheTVDB v4 API key is not configured",
            ));
        }

        // 1. Direct TVDB ID
        for ext in &query.external_ids {
            if ext.namespace.eq_ignore_ascii_case("tvdb")
                && let Some(id) = parse_tvdb_id(&ext.value)
            {
                return match query.kind {
                    MediaKind::Tv => {
                        fetch_series_detail(&cfg, id, query.season, query.episode, &query.languages)
                            .map(Some)
                    }
                    MediaKind::Movie => fetch_movie_detail(&cfg, id, &query.languages).map(Some),
                };
            }
        }

        // 2. Cross-ID lookup via IMDb / TMDB remoteid
        for ext in &query.external_ids {
            if (ext.namespace.eq_ignore_ascii_case("imdb")
                || ext.namespace.eq_ignore_ascii_case("tmdb"))
                && !ext.value.trim().is_empty()
                && let Ok(Some((found_kind, id))) =
                    find_by_remote_id(&cfg, ext.value.trim(), query.kind)
            {
                return match found_kind {
                    MediaKind::Tv => {
                        fetch_series_detail(&cfg, id, query.season, query.episode, &query.languages)
                            .map(Some)
                    }
                    MediaKind::Movie => fetch_movie_detail(&cfg, id, &query.languages).map(Some),
                };
            }
        }

        // 3. Search by title + year
        let hits = Self::search(query.clone(), 5)?;
        if let Some(first) = hits.first()
            && let Some(id) = parse_tvdb_id(&first.external_id)
        {
            return match first.kind {
                MediaKind::Tv => {
                    fetch_series_detail(&cfg, id, query.season, query.episode, &query.languages)
                        .map(Some)
                }
                MediaKind::Movie => fetch_movie_detail(&cfg, id, &query.languages).map(Some),
            };
        }
        Ok(None)
    }
}

#[derive(Deserialize)]
struct TvdbPersonAlias {
    name: Option<String>,
    language: Option<String>,
}

#[derive(Deserialize)]
struct TvdbPersonBio {
    biography: Option<String>,
    language: Option<String>,
}

#[derive(Deserialize)]
struct TvdbPersonExtended {
    id: u64,
    name: Option<String>,
    image: Option<String>,
    birth: Option<String>,
    death: Option<String>,
    #[serde(rename = "birthPlace")]
    birth_place: Option<String>,
    gender: Option<u8>,
    #[serde(default)]
    aliases: Vec<TvdbPersonAlias>,
    #[serde(default)]
    biographies: Vec<TvdbPersonBio>,
    #[serde(rename = "remoteIds", default)]
    remote_ids: Vec<TvdbRemoteId>,
}

fn valid_imdb_person_id(raw: &str) -> Option<String> {
    let s = raw.trim();
    let digits = s.strip_prefix("nm")?;
    if (7..=12).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) {
        Some(s.to_owned())
    } else {
        None
    }
}

fn extract_person_imdb_id(remote_ids: &[TvdbRemoteId]) -> Option<String> {
    for r in remote_ids {
        let val = r.id.trim();
        let src = r
            .source_name
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if (src.contains("imdb") || val.starts_with("nm"))
            && let Some(imdb) = valid_imdb_person_id(val)
        {
            return Some(imdb);
        }
    }
    None
}

fn extract_person_external_links(
    remote_ids: &[TvdbRemoteId],
) -> (Vec<(PersonLinkPlatform, String)>, Option<String>) {
    let mut links = Vec::new();
    let mut homepage = None;
    for r in remote_ids {
        let val = r.id.trim();
        if val.is_empty() {
            continue;
        }
        let src = r
            .source_name
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if src.contains("official") && (val.starts_with("https://") || val.starts_with("http://")) {
            homepage.get_or_insert_with(|| val.to_owned());
            continue;
        }
        let pair = if src.contains("imdb") || val.starts_with("nm") {
            valid_imdb_person_id(val)
                .map(|id| (PersonLinkPlatform::Imdb, format!("https://www.imdb.com/name/{id}")))
        } else if (src.contains("twitter") || src == "x") && !val.contains('/') {
            Some((PersonLinkPlatform::X, format!("https://x.com/{val}")))
        } else if src.contains("instagram") && !val.contains('/') {
            Some((
                PersonLinkPlatform::Instagram,
                format!("https://www.instagram.com/{val}"),
            ))
        } else if src.contains("facebook") && !val.contains('/') {
            Some((
                PersonLinkPlatform::Facebook,
                format!("https://www.facebook.com/{val}"),
            ))
        } else if src.contains("youtube") && (val.starts_with("https://") || val.starts_with("http://")) {
            Some((PersonLinkPlatform::Youtube, val.to_owned()))
        } else {
            None
        };
        if let Some((platform, url)) = pair
            && !links.iter().any(|(p, _)| *p == platform)
        {
            links.push((platform, url));
        }
    }
    (links, homepage)
}

impl PersonScraperGuest for TheTvdbScraper {
    fn get_person_details(
        source: ExternalId,
        languages: Vec<String>,
    ) -> Result<ScrapedPerson, ExtensionError> {
        if !source.namespace.eq_ignore_ascii_case("tvdb") {
            return Err(err_invalid("TheTVDB person lookup requires a tvdb ID"));
        }
        let id = parse_tvdb_id(&source.value)
            .ok_or_else(|| err_invalid("Invalid TheTVDB person ID"))?;
        let cfg = load_config_strict()?;
        if cfg.api_key.trim().is_empty() {
            return Err(err(
                ErrorCode::AuthRequired,
                "TheTVDB v4 API key is not configured",
            ));
        }
        let p: TvdbPersonExtended = tvdb_get(&cfg, &format!("/people/{id}/extended"), &[])?;
        if p.id != id {
            return Err(err_invalid("Mismatched TheTVDB person ID"));
        }
        let name = non_empty(p.name)
            .ok_or_else(|| err_not_found("TheTVDB person has no name"))?;
        let langs = tvdb_lang_chain(&languages, &cfg.language, None);
        let mut localized_names = Vec::new();
        let mut aliases = Vec::new();
        for alias in &p.aliases {
            let Some(alias_name) = alias.name.as_deref().and_then(non_empty_str) else {
                continue;
            };
            if let Some(lang) = alias.language.as_deref().and_then(non_empty_str) {
                let tag = match lang.as_str() {
                    "zho" => "zh-CN",
                    "zhtw" => "zh-TW",
                    "eng" => "en",
                    "jpn" => "ja",
                    "kor" => "ko",
                    other => other,
                };
                if !localized_names.iter().any(|(l, _)| l == tag) {
                    localized_names.push((tag.to_owned(), alias_name.clone()));
                }
            }
            if alias_name != name && !aliases.contains(&alias_name) {
                aliases.push(alias_name);
            }
        }
        let (biography_language, biography) = langs
            .iter()
            .find_map(|lang| {
                p.biographies.iter().find_map(|b| {
                    if b.language
                        .as_deref()
                        .is_some_and(|l| l.eq_ignore_ascii_case(lang))
                    {
                        non_empty(b.biography.clone()).map(|bio| (lang.clone(), bio))
                    } else {
                        None
                    }
                })
            })
            .or_else(|| {
                p.biographies.iter().find_map(|b| {
                    non_empty(b.biography.clone())
                        .map(|bio| (b.language.clone().unwrap_or_else(|| "eng".into()), bio))
                })
            })
            .unzip();
        let mut external_ids = vec![ExternalId {
            namespace: "tvdb".into(),
            value: id.to_string(),
        }];
        if let Some(imdb) = extract_person_imdb_id(&p.remote_ids) {
            external_ids.push(ExternalId {
                namespace: "imdb".into(),
                value: imdb,
            });
        }
        let (external_links, homepage) = extract_person_external_links(&p.remote_ids);
        let gender = match p.gender {
            Some(1) => Some("male".into()),
            Some(2) => Some("female".into()),
            Some(3) => Some("non_binary".into()),
            _ => None,
        };
        Ok(ScrapedPerson {
            external_ids,
            external_links,
            name,
            original_name: None,
            localized_names,
            aliases,
            biography,
            biography_language,
            gender,
            birthday: p.birth.as_deref().and_then(normalize_date),
            deathday: p.death.as_deref().and_then(normalize_date),
            place_of_birth: non_empty(p.birth_place),
            profile_url: non_empty(p.image),
            profile_fetch_auth: None,
            homepage,
            known_for_department: None,
        })
    }
}

impl IdentityGuest for TheTvdbScraper {
    fn resolve_person(query: PersonIdentityQuery) -> Result<Vec<ExternalId>, ExtensionError> {
        let cfg = load_config_strict()?;
        if cfg.api_key.trim().is_empty() {
            return Err(err(
                ErrorCode::AuthRequired,
                "TheTVDB v4 API key is not configured",
            ));
        }
        match query.source.namespace.as_str() {
            "tvdb" if query.targets.iter().any(|t| t == "imdb") => {
                let id = parse_tvdb_id(&query.source.value)
                    .ok_or_else(|| err_invalid("Invalid TheTVDB person ID"))?;
                let p: TvdbPersonExtended = tvdb_get(&cfg, &format!("/people/{id}/extended"), &[])?;
        if p.id != id {
            return Err(err_invalid("Mismatched TheTVDB person ID"));
        }
                Ok(extract_person_imdb_id(&p.remote_ids)
                    .map(|imdb| ExternalId {
                        namespace: "imdb".into(),
                        value: imdb,
                    })
                    .into_iter()
                    .collect())
            }
            "imdb" if query.targets.iter().any(|t| t == "tvdb") => {
                let imdb = valid_imdb_person_id(&query.source.value)
                    .ok_or_else(|| err_invalid("Invalid IMDb person ID"))?;
                let items: Vec<RemoteIdResult> =
                    tvdb_get(&cfg, &format!("/search/remoteid/{imdb}"), &[])?;
                let mut found: Vec<u64> = items
                    .into_iter()
                    .filter_map(|item| item.people.map(|p| p.id))
                    .filter(|&id| id > 0)
                    .collect();
                found.sort_unstable();
                found.dedup();
                match found.as_slice() {
                    [] => Ok(vec![]),
                    [id] => Ok(vec![ExternalId {
                        namespace: "tvdb".into(),
                        value: id.to_string(),
                    }]),
                    _ => Err(err_invalid("Ambiguous TheTVDB person remoteid result")),
                }
            }
            _ => Ok(vec![]),
        }
    }

    fn resolve(_query: IdentityQuery) -> Result<Vec<ExternalId>, ExtensionError> {
        Ok(vec![])
    }
}

export_extension!(TheTvdbScraper);
