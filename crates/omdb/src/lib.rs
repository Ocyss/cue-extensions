use cue_extension_sdk::{
    CreditRole, CustomField, CustomFieldKind, ExtensionGuest, ScrapeQuery, ScrapedCredit,
    ArtworkKind, ScrapedArtwork, ScrapedEpisode, ScrapedMedia, ScrapedRating, ScrapedSeason, ScraperGuest, SearchHit,
    export_extension,
    prelude::{
        ErrorCode, ExtensionError, ExternalId, HttpClient, MediaKind, config_or_default, err,
        err_invalid, err_not_found, host, kv_get_cached, kv_set_cached, normalize_date, parse_year,
        score_title_year,
    },
};
use serde::{Deserialize, Serialize};

/// Cache IMDb-keyed OMDb responses for 7 days to preserve the 1,000 req/day free quota.
const OMDB_CACHE_TTL_MS: i64 = 7 * 24 * 3600 * 1000;

#[derive(Debug, Deserialize)]
struct OmdbConfig {
    #[serde(default)]
    api_key: String,
    #[serde(default = "default_base_url")]
    base_url: String,
}

fn default_base_url() -> String {
    "https://www.omdbapi.com".to_owned()
}

impl Default for OmdbConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            base_url: default_base_url(),
        }
    }
}

impl OmdbConfig {
    fn effective_base_url(&self) -> &str {
        let s = self.base_url.trim().trim_end_matches('/');
        if s.is_empty() {
            "https://www.omdbapi.com"
        } else {
            s
        }
    }
}

fn load_config_strict() -> Result<OmdbConfig, ExtensionError> {
    let raw = host::get_config();
    let cfg: OmdbConfig = if raw.trim().is_empty() {
        OmdbConfig::default()
    } else {
        serde_json::from_str(&raw)
            .map_err(|e| err_invalid(format!("OMDb config JSON invalid: {e}")))?
    };
    if cfg.api_key.trim().is_empty() {
        return Err(err(ErrorCode::AuthRequired, "OMDb API key is not configured"));
    }
    Ok(cfg)
}

#[derive(Serialize, Deserialize)]
struct OmdbRatingEntry {
    #[serde(rename = "Source")]
    source: String,
    #[serde(rename = "Value")]
    value: String,
}

#[derive(Serialize, Deserialize)]
struct OmdbResponse {
    #[serde(rename = "Response", default)]
    response: String,
    #[serde(rename = "Error")]
    error: Option<String>,
    #[serde(rename = "Title")]
    title: Option<String>,
    #[serde(rename = "Year")]
    year: Option<String>,
    #[serde(rename = "Rated")]
    rated: Option<String>,
    #[serde(rename = "Released")]
    released: Option<String>,
    #[serde(rename = "Runtime")]
    runtime: Option<String>,
    #[serde(rename = "Genre")]
    genre: Option<String>,
    #[serde(rename = "Director")]
    director: Option<String>,
    #[serde(rename = "Writer")]
    writer: Option<String>,
    #[serde(rename = "Actors")]
    actors: Option<String>,
    #[serde(rename = "Plot")]
    plot: Option<String>,
    #[serde(rename = "Language")]
    language: Option<String>,
    #[serde(rename = "Country")]
    country: Option<String>,
    #[serde(rename = "Awards")]
    awards: Option<String>,
    #[serde(rename = "Poster")]
    poster: Option<String>,
    #[serde(rename = "Ratings", default)]
    ratings: Vec<OmdbRatingEntry>,
    #[serde(rename = "imdbRating")]
    imdb_rating: Option<String>,
    #[serde(rename = "imdbVotes")]
    imdb_votes: Option<String>,
    #[serde(rename = "imdbID")]
    imdb_id: Option<String>,
    #[serde(rename = "Type")]
    media_type: Option<String>,
    #[serde(rename = "BoxOffice")]
    box_office: Option<String>,
    #[serde(rename = "totalSeasons")]
    total_seasons: Option<String>,
}

#[derive(Deserialize)]
struct OmdbSearchResp {
    #[serde(rename = "Response", default)]
    response: String,
    #[serde(rename = "Search", default)]
    search: Vec<OmdbSearchItem>,
}

#[derive(Deserialize)]
struct OmdbSearchItem {
    #[serde(rename = "Title")]
    title: String,
    #[serde(rename = "Year")]
    year: Option<String>,
    #[serde(rename = "imdbID")]
    imdb_id: String,
    #[serde(rename = "Type")]
    media_type: Option<String>,
    #[serde(rename = "Poster")]
    poster: Option<String>,
}

#[derive(Deserialize)]
struct OmdbSeasonResp {
    #[serde(rename = "Response", default)]
    response: String,
    #[serde(rename = "Season")]
    season: Option<String>,
    #[serde(rename = "Episodes", default)]
    episodes: Vec<OmdbSeasonEp>,
}

#[derive(Deserialize)]
struct OmdbSeasonEp {
    #[serde(rename = "Title")]
    title: Option<String>,
    #[serde(rename = "Released")]
    released: Option<String>,
    #[serde(rename = "Episode")]
    episode: Option<String>,
    #[serde(rename = "imdbRating")]
    imdb_rating: Option<String>,
}

fn clean_omdb_str(s: Option<String>) -> Option<String> {
    let trimmed = s?.trim().to_owned();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("N/A") {
        None
    } else {
        Some(trimmed)
    }
}

fn parse_runtime_seconds(s: Option<&str>) -> Option<i64> {
    let digits: String = s?.chars().take_while(|c| c.is_ascii_digit()).collect();
    let mins = digits.parse::<i64>().ok()?;
    (mins > 0).then_some(mins * 60)
}

fn parse_votes(s: Option<&str>) -> Option<i64> {
    let cleaned: String = s?.chars().filter(|c| c.is_ascii_digit()).collect();
    cleaned.parse::<i64>().ok().filter(|&v| v > 0)
}

fn parse_ratings(resp: &OmdbResponse) -> Vec<ScrapedRating> {
    let mut out = Vec::new();
    let votes = parse_votes(resp.imdb_votes.as_deref());
    if let Some(raw) = clean_omdb_str(resp.imdb_rating.clone())
        && let Ok(val) = raw.parse::<f64>()
        && val > 0.0
    {
        out.push(ScrapedRating {
            provider: "imdb".to_owned(),
            value: (val * 10.0).round() / 10.0,
            max_value: Some(10.0),
            vote_count: votes,
        });
    }
    for entry in &resp.ratings {
        let src = entry.source.trim().to_ascii_lowercase();
        let val_s = entry.value.trim();
        if src.contains("rotten tomatoes") {
            if let Some(pct) = val_s.strip_suffix('%').and_then(|n| n.parse::<f64>().ok()) {
                out.push(ScrapedRating {
                    provider: "rotten_tomatoes".to_owned(),
                    value: pct,
                    max_value: Some(100.0),
                    vote_count: None,
                });
            }
        } else if src.contains("metacritic")
            && let Some((num, _)) = val_s.split_once('/')
            && let Ok(score) = num.trim().parse::<f64>()
        {
            out.push(ScrapedRating {
                provider: "metacritic".to_owned(),
                value: score,
                max_value: Some(100.0),
                vote_count: None,
            });
        }
    }
    out
}

fn omdb_get<T: serde::de::DeserializeOwned>(
    cfg: &OmdbConfig,
    params: &[(&str, String)],
) -> Result<T, ExtensionError> {
    let client = HttpClient::builder()
        .base_url(cfg.effective_base_url())
        .default_header("Accept", "application/json")
        .default_timeout_ms(15_000)
        .build();
    let mut q: Vec<(String, String)> = params
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect();
    q.push(("apikey".to_owned(), cfg.api_key.trim().to_owned()));
    client.get("/").query(&q).send_checked_json("OMDb")
}

fn fetch_by_imdb_id_cached(
    cfg: &OmdbConfig,
    imdb_id: &str,
) -> Result<OmdbResponse, ExtensionError> {
    let normalized = imdb_id.trim().trim_start_matches("imdb:").to_ascii_lowercase();
    let cache_key = format!("omdb:i:{normalized}");
    if let Some(cached) = kv_get_cached::<OmdbResponse>(&cache_key) {
        return Ok(cached);
    }
    let resp: OmdbResponse =
        omdb_get(cfg, &[("i", normalized), ("plot", "full".to_owned())])?;
    if resp.response.eq_ignore_ascii_case("true") {
        let _ = kv_set_cached(&cache_key, &resp, OMDB_CACHE_TTL_MS);
    }
    Ok(resp)
}

fn convert_omdb_media(
    resp: OmdbResponse,
    fallback_kind: MediaKind,
) -> Result<ScrapedMedia, ExtensionError> {
    if !resp.response.eq_ignore_ascii_case("true") {
        return Err(err_not_found(
            resp.error
                .unwrap_or_else(|| "OMDb found no matching entry".to_owned()),
        ));
    }
    let imdb_id = clean_omdb_str(resp.imdb_id.clone())
        .ok_or_else(|| err_not_found("OMDb response missing imdbID"))?;
    let title = clean_omdb_str(resp.title.clone()).unwrap_or_else(|| imdb_id.clone());
    let kind = match resp.media_type.as_deref() {
        Some("series") => MediaKind::Tv,
        Some("movie") => MediaKind::Movie,
        _ => fallback_kind,
    };

    let ratings = parse_ratings(&resp);
    let genres: Vec<String> = clean_omdb_str(resp.genre.clone())
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let countries: Vec<String> = clean_omdb_str(resp.country.clone())
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let mut credits = Vec::new();
    if let Some(dirs) = clean_omdb_str(resp.director.clone()) {
        for name in dirs.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            credits.push(ScrapedCredit {
                name: name.to_owned(),
                role: CreditRole::Director,
                character: None,
                original_name: None,
                external_ids: vec![],
                profile_url: None,
                profile_fetch_auth: None,
            });
        }
    }
    if let Some(writers) = clean_omdb_str(resp.writer.clone()) {
        for name in writers.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            credits.push(ScrapedCredit {
                name: name.to_owned(),
                role: CreditRole::Writer,
                character: None,
                original_name: None,
                external_ids: vec![],
                profile_url: None,
                profile_fetch_auth: None,
            });
        }
    }
    if let Some(actors) = clean_omdb_str(resp.actors.clone()) {
        for name in actors.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            credits.push(ScrapedCredit {
                name: name.to_owned(),
                role: CreditRole::Actor,
                character: None,
                original_name: None,
                external_ids: vec![],
                profile_url: None,
                profile_fetch_auth: None,
            });
        }
    }

    let mut custom_fields = Vec::new();
    if let Some(awards) = clean_omdb_str(resp.awards.clone()) {
        custom_fields.push(CustomField {
            key: "awards".to_owned(),
            label: None,
            value: awards,
            kind: Some(CustomFieldKind::Text),
        });
    }
    if let Some(box_office) = clean_omdb_str(resp.box_office.clone()) {
        custom_fields.push(CustomField {
            key: "box_office".to_owned(),
            label: None,
            value: box_office,
            kind: Some(CustomFieldKind::Text),
        });
    }

    let premiered = clean_omdb_str(resp.released.clone())
        .as_deref()
        .and_then(normalize_date);
    let release_year = resp
        .year
        .as_deref()
        .and_then(parse_year)
        .or_else(|| premiered.as_deref().and_then(parse_year));

    let total_seasons =
        clean_omdb_str(resp.total_seasons).and_then(|s| s.parse::<u32>().ok());

    Ok(ScrapedMedia {
        kind,
        primary_external_id: imdb_id.clone(),
        title,
        original_title: None,
        plot: clean_omdb_str(resp.plot),
        outline: None,
        tagline: None,
        release_year,
        premiered,
        runtime_seconds: parse_runtime_seconds(resp.runtime.as_deref()),
        content_rating: clean_omdb_str(resp.rated),
        genres,
        tags: Vec::new(),
        countries,
        original_language: clean_omdb_str(resp.language)
            .and_then(|l| l.split(',').next().map(|s| s.trim().to_owned())),
        studios: Vec::new(),
        ratings,
        external_ids: vec![ExternalId {
            namespace: "imdb".to_owned(),
            value: imdb_id,
        }],
        credits,
        poster_url: clean_omdb_str(resp.poster.clone()),
        backdrop_url: None,
        logo_url: None,
        artworks: clean_omdb_str(resp.poster)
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
        status: None,
        total_seasons,
        total_episodes: None,
        last_aired_date: None,
        next_air_date: None,
        air_schedule: None,
        seasons: Vec::new(),
        season: None,
        episode: None,
        custom_fields,
    })
}

struct OmdbScraper;

impl ExtensionGuest for OmdbScraper {
    fn health() -> Result<String, ExtensionError> {
        let cfg = load_config_strict()?;
        let resp: OmdbResponse = omdb_get(&cfg, &[("i", "tt0111161".to_owned())])?;
        if resp.response.eq_ignore_ascii_case("true") {
            Ok("ok (OMDb API reachable)".to_owned())
        } else {
            Err(err(
                ErrorCode::AuthRequired,
                resp.error
                    .unwrap_or_else(|| "OMDb API verification failed".to_owned()),
            ))
        }
    }
}

impl ScraperGuest for OmdbScraper {
    fn search(query: ScrapeQuery, limit: u32) -> Result<Vec<SearchHit>, ExtensionError> {
        let cfg = load_config_strict()?;
        let title = query.title.trim();
        if title.is_empty() {
            return Ok(Vec::new());
        }
        let mut params = vec![
            ("s", title.to_owned()),
            (
                "type",
                match query.kind {
                    MediaKind::Movie => "movie".to_owned(),
                    MediaKind::Tv => "series".to_owned(),
                },
            ),
        ];
        if let Some(y) = query.year {
            params.push(("y", y.to_string()));
        }
        let resp: OmdbSearchResp = omdb_get(&cfg, &params)?;
        if !resp.response.eq_ignore_ascii_case("true") {
            return Ok(Vec::new());
        }
        let mut hits: Vec<SearchHit> = resp
            .search
            .into_iter()
            .take(limit.clamp(1, 20) as usize)
            .map(|item| {
                let release_year = item.year.as_deref().and_then(parse_year);
                let score = score_title_year(title, query.year, &item.title, None, release_year);
                SearchHit {
                    external_id: item.imdb_id,
                    kind: match item.media_type.as_deref() {
                        Some("series") => MediaKind::Tv,
                        _ => MediaKind::Movie,
                    },
                    title: item.title,
                    original_title: None,
                    release_year,
                    poster_url: clean_omdb_str(item.poster),
                    score,
                }
            })
            .collect();
        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        Ok(hits)
    }

    fn get_details(
        external_id: String,
        kind: MediaKind,
        _season: Option<i32>,
        _episode: Option<i32>,
        _languages: Vec<String>,
    ) -> Result<ScrapedMedia, ExtensionError> {
        let cfg = load_config_strict()?;
        let imdb_id = external_id.trim().trim_start_matches("imdb:");
        if imdb_id.is_empty() {
            return Err(err_invalid("Invalid IMDb ID"));
        }
        let resp = fetch_by_imdb_id_cached(&cfg, imdb_id)?;
        convert_omdb_media(resp, kind)
    }

    fn get_season_episodes(
        external_id: String,
        season_number: i32,
        _languages: Vec<String>,
    ) -> Result<ScrapedSeason, ExtensionError> {
        let cfg = load_config_strict()?;
        let imdb_id = external_id.trim().trim_start_matches("imdb:");
        let resp: OmdbSeasonResp = omdb_get(
            &cfg,
            &[
                ("i", imdb_id.to_owned()),
                ("Season", season_number.to_string()),
            ],
        )?;
        if !resp.response.eq_ignore_ascii_case("true") {
            return Err(err_not_found(format!(
                "OMDb season {season_number} not found for {imdb_id}"
            )));
        }
        let sn = resp
            .season
            .as_deref()
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(season_number);
        let episodes: Vec<ScrapedEpisode> = resp
            .episodes
            .into_iter()
            .enumerate()
            .map(|(idx, e)| {
                let en = e
                    .episode
                    .as_deref()
                    .and_then(|s| s.parse::<i32>().ok())
                    .unwrap_or((idx + 1) as i32);
                let rating = clean_omdb_str(e.imdb_rating)
                    .and_then(|s| s.parse::<f64>().ok())
                    .filter(|&v| v > 0.0)
                    .map(|v| ScrapedRating {
                        provider: "imdb".to_owned(),
                        value: (v * 10.0).round() / 10.0,
                        max_value: Some(10.0),
                        vote_count: None,
                    });
                let premiered = clean_omdb_str(e.released)
                    .as_deref()
                    .and_then(normalize_date);
                ScrapedEpisode {
                    season_number: sn,
                    episode_number: en,
                    absolute_number: None,
                    title: clean_omdb_str(e.title).unwrap_or_else(|| format!("Episode {en}")),
                    plot: None,
                    premiered,
                    runtime_seconds: None,
                    rating,
                    still_url: None,
                    still_fetch_auth: None,
                    custom_fields: Vec::new(),
                    linked_movie_ids: Vec::new(),
                    airs_before_season: None,
                    airs_before_episode: None,
                    airs_after_season: None,
                }
            })
            .collect();
        let count = episodes.len() as u32;
        Ok(ScrapedSeason {
            season_number: sn,
            title: format!("Season {sn}"),
            plot: None,
            premiered: episodes.first().and_then(|e| e.premiered.clone()),
            expected_episode_count: Some(count),
            poster_url: None,
            poster_fetch_auth: None,
            episodes,
            custom_fields: Vec::new(),
        })
    }

    fn scrape(query: ScrapeQuery) -> Result<Option<ScrapedMedia>, ExtensionError> {
        let cfg: OmdbConfig = config_or_default();
        if cfg.api_key.trim().is_empty() {
            return Err(err(ErrorCode::AuthRequired, "OMDb API key is not configured"));
        }
        // 1. Direct IMDb ID lookup (cached 7 days; ideal for complementary cross-ID enrichment)
        for ext in &query.external_ids {
            if ext.namespace.eq_ignore_ascii_case("imdb") && !ext.value.trim().is_empty() {
                let resp = fetch_by_imdb_id_cached(&cfg, &ext.value)?;
                return match convert_omdb_media(resp, query.kind) {
                    Ok(m) => Ok(Some(m)),
                    Err(e) if e.code == ErrorCode::NotFound => Ok(None),
                    Err(e) => Err(e),
                };
            }
        }
        // 2. Exact title (+ optional year) lookup
        let title = query.title.trim();
        if title.is_empty() {
            return Ok(None);
        }
        let mut params = vec![
            ("t", title.to_owned()),
            (
                "type",
                match query.kind {
                    MediaKind::Movie => "movie".to_owned(),
                    MediaKind::Tv => "series".to_owned(),
                },
            ),
            ("plot", "full".to_owned()),
        ];
        if let Some(y) = query.year {
            params.push(("y", y.to_string()));
        }
        let resp: OmdbResponse = omdb_get(&cfg, &params)?;
        if resp.response.eq_ignore_ascii_case("true")
            && let Some(id) = clean_omdb_str(resp.imdb_id.clone())
        {
            let _ = kv_set_cached(
                &format!("omdb:i:{}", id.to_ascii_lowercase()),
                &resp,
                OMDB_CACHE_TTL_MS,
            );
        }
        match convert_omdb_media(resp, query.kind) {
            Ok(m) => Ok(Some(m)),
            Err(e) if e.code == ErrorCode::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

export_extension!(OmdbScraper);
