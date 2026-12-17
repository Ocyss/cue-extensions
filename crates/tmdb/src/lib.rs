use cue_extension_sdk::{
    ArtworkKind, Chart, ChartItem, CreditRole, CustomField, CustomFieldKind, DiscoveryGuest,
    ExtensionGuest, ScrapeQuery, ScrapedArtwork, ScrapedCredit, ScrapedEpisode, ScrapedMedia,
    ScrapedRating, ScrapedSeason, ScraperGuest, SearchHit, SeriesStatus, export_extension,
    prelude::{
        ErrorCode, ExtensionError, ExternalId, HttpClient, MediaKind, config_or_default, err,
        err_invalid, host, language_chain, non_empty, non_empty_str, normalize_date, parse_year,
        score_title_year,
    },
    t,
};
use cue_extension_sdk::{IdentityGuest, IdentityQuery, PersonIdentityQuery, PersonScraperGuest, ScrapedPerson};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct TmdbConfig {
    #[serde(default)]
    api_key: String,
    #[serde(default = "default_language")]
    language: String,
    #[serde(default = "default_base_url")]
    base_url: String,
    #[serde(default = "default_image_base_url")]
    image_base_url: String,
    #[serde(default = "default_true")]
    include_adult: bool,
}

fn default_language() -> String {
    "zh-CN".to_owned()
}
fn default_base_url() -> String {
    "https://api.themoviedb.org/3".to_owned()
}
fn default_image_base_url() -> String {
    "https://image.tmdb.org/t/p".to_owned()
}
fn default_true() -> bool {
    true
}

impl Default for TmdbConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            language: default_language(),
            base_url: default_base_url(),
            image_base_url: default_image_base_url(),
            include_adult: true,
        }
    }
}

impl TmdbConfig {
    fn effective_base_url(&self) -> &str {
        let s = self.base_url.trim().trim_end_matches('/');
        if s.is_empty() {
            "https://api.themoviedb.org/3"
        } else {
            s
        }
    }

    fn effective_image_base(&self) -> &str {
        let s = self.image_base_url.trim().trim_end_matches('/');
        if s.is_empty() {
            "https://image.tmdb.org/t/p"
        } else {
            s
        }
    }

    fn effective_chain(&self, query_langs: &[String]) -> Vec<String> {
        let default_lang = {
            let s = self.language.trim();
            if s.is_empty() { "zh-CN" } else { s }
        };
        language_chain(query_langs, default_lang)
    }

    fn primary_api_lang(&self, chain: &[String]) -> String {
        for tag in chain {
            if tag.eq_ignore_ascii_case("original") {
                continue;
            }
            if let Some(loc) = host::resolve_locale(tag) {
                if let (Some(iso), Some(region)) = (loc.iso639_1.as_deref(), loc.region.as_deref())
                {
                    return format!("{iso}-{region}");
                }
                return loc.bcp47;
            }
            return tag.clone();
        }
        let s = self.language.trim();
        if s.is_empty() {
            "zh-CN".to_owned()
        } else {
            s.to_owned()
        }
    }

    fn image_url(&self, size: &str, path: Option<&str>) -> Option<String> {
        let p = path?.trim();
        if p.is_empty() {
            return None;
        }
        let normalized = if p.starts_with('/') {
            p.to_owned()
        } else {
            format!("/{p}")
        };
        Some(format!(
            "{}/{size}{normalized}",
            self.effective_image_base()
        ))
    }
}

fn load_config_strict() -> Result<TmdbConfig, ExtensionError> {
    let raw = host::get_config();
    let cfg: TmdbConfig = if raw.trim().is_empty() {
        TmdbConfig::default()
    } else {
        serde_json::from_str(&raw)
            .map_err(|e| err_invalid(format!("TMDB config JSON invalid: {e}")))?
    };
    if cfg.api_key.trim().is_empty() {
        return Err(err(
            ErrorCode::AuthRequired,
            "TMDB API key or v4 read access token is not configured",
        ));
    }
    Ok(cfg)
}

fn is_bearer_token(key: &str) -> bool {
    key.len() > 64 || key.contains('.')
}

fn tmdb_get<T: serde::de::DeserializeOwned>(
    cfg: &TmdbConfig,
    path: &str,
    params: &[(&str, String)],
) -> Result<T, ExtensionError> {
    let key = cfg.api_key.trim();
    if key.is_empty() {
        return Err(err(
            ErrorCode::AuthRequired,
            "TMDB API key or v4 read access token is not configured",
        ));
    }
    let client = HttpClient::builder()
        .base_url(cfg.effective_base_url())
        .default_header("Accept", "application/json")
        .default_timeout_ms(15_000)
        .build();

    let mut req = client.get(path);
    let mut query: Vec<(String, String)> = params
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect();
    if is_bearer_token(key) {
        req = req.header("Authorization", format!("Bearer {key}"));
    } else {
        query.push(("api_key".to_owned(), key.to_owned()));
    }
    if !query.is_empty() {
        req = req.query(&query);
    }

    req.send_checked_json("TMDB")
}

fn tmdb_movie_genre_key(id: u32) -> Option<&'static str> {
    match id {
        28 => Some("action"),
        12 => Some("adventure"),
        16 => Some("animation"),
        35 => Some("comedy"),
        80 => Some("crime"),
        99 => Some("documentary"),
        18 => Some("drama"),
        10751 => Some("family"),
        14 => Some("fantasy"),
        36 => Some("history"),
        27 => Some("horror"),
        10402 => Some("music"),
        9648 => Some("mystery"),
        10749 => Some("romance"),
        878 => Some("sci_fi"),
        53 => Some("thriller"),
        10752 => Some("war"),
        37 => Some("western"),
        _ => None,
    }
}

fn tmdb_tv_genre_key(id: u32) -> Option<&'static str> {
    match id {
        10759 => Some("action"),
        16 => Some("animation"),
        35 => Some("comedy"),
        80 => Some("crime"),
        99 => Some("documentary"),
        18 => Some("drama"),
        10751 => Some("family"),
        10762 => Some("kids"),
        9648 => Some("mystery"),
        10763 => Some("news"),
        10764 => Some("reality"),
        10765 => Some("sci_fi"),
        10766 => Some("soap"),
        10767 => Some("talk"),
        10768 => Some("war"),
        37 => Some("western"),
        _ => None,
    }
}

fn parse_tmdb_id(raw: &str) -> Option<u64> {
    let trimmed = raw
        .trim()
        .trim_start_matches("tmdb:")
        .trim_start_matches("tmdb-");
    trimmed.parse::<u64>().ok()
}

// ---------------------------------------------------------------------------
// TMDB API DTOs
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct ConfigResp {
    images: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct SearchResp<T> {
    #[serde(default)]
    results: Vec<T>,
}

#[derive(Deserialize)]
struct SearchMovieItem {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    original_title: String,
    release_date: Option<String>,
    poster_path: Option<String>,
}

#[derive(Deserialize)]
struct SearchTvItem {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    original_name: String,
    first_air_date: Option<String>,
    poster_path: Option<String>,
}

#[derive(Deserialize)]
struct FindResp {
    #[serde(default)]
    movie_results: Vec<FindItem>,
    #[serde(default)]
    tv_results: Vec<FindItem>,
}

#[derive(Deserialize)]
struct FindItem {
    id: u64,
}

#[derive(Deserialize)]
struct TmdbGenre {
    id: u32,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct TmdbCountry {
    iso_3166_1: String,
}

#[derive(Deserialize)]
struct TmdbCompany {
    name: String,
}

#[derive(Deserialize)]
struct TmdbCollection {
    name: String,
}

#[derive(Deserialize)]
struct TmdbExternalIds {
    id: Option<u64>,
    imdb_id: Option<String>,
    tvdb_id: Option<u64>,
}

#[derive(Deserialize)]
struct TmdbCredits {
    #[serde(default)]
    cast: Vec<TmdbCast>,
    #[serde(default)]
    crew: Vec<TmdbCrew>,
}

#[derive(Deserialize)]
struct TmdbCast {
    id: Option<u64>,
    name: String,
    character: Option<String>,
    original_name: Option<String>,
    profile_path: Option<String>,
}

#[derive(Deserialize)]
struct TmdbCrew {
    id: Option<u64>,
    name: String,
    job: Option<String>,
    original_name: Option<String>,
    profile_path: Option<String>,
}

#[derive(Deserialize)]
struct TmdbCreator {
    id: Option<u64>,
    name: String,
    original_name: Option<String>,
    profile_path: Option<String>,
}

#[derive(Deserialize)]
struct TmdbImages {
    #[serde(default)]
    backdrops: Vec<TmdbImageAsset>,
    #[serde(default)]
    posters: Vec<TmdbImageAsset>,
    #[serde(default)]
    logos: Vec<TmdbImageAsset>,
}

#[derive(Deserialize)]
struct TmdbImageAsset {
    file_path: String,
    iso_639_1: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    vote_average: f64,
    #[serde(default)]
    vote_count: u32,
}

#[derive(Deserialize)]
struct TmdbReleaseDatesWrap {
    #[serde(default)]
    results: Vec<TmdbReleaseCountry>,
}

#[derive(Deserialize)]
struct TmdbReleaseCountry {
    iso_3166_1: String,
    #[serde(default)]
    release_dates: Vec<TmdbReleaseEntry>,
}

#[derive(Deserialize)]
struct TmdbReleaseEntry {
    certification: Option<String>,
}

#[derive(Deserialize)]
struct TmdbContentRatingsWrap {
    #[serde(default)]
    results: Vec<TmdbContentRating>,
}

#[derive(Deserialize)]
struct TmdbContentRating {
    iso_3166_1: String,
    rating: String,
}

#[derive(Deserialize)]
struct TmdbTranslationsWrap {
    #[serde(default)]
    translations: Vec<TmdbTranslationEntry>,
}

#[derive(Deserialize)]
struct TmdbTranslationEntry {
    #[serde(default)]
    iso_639_1: String,
    #[serde(default)]
    iso_3166_1: String,
    #[serde(default)]
    data: TmdbTranslationData,
}

#[derive(Deserialize, Default)]
struct TmdbTranslationData {
    title: Option<String>,
    name: Option<String>,
    overview: Option<String>,
    tagline: Option<String>,
}

#[derive(Deserialize)]
struct TmdbMovieDetail {
    imdb_id: Option<String>,
    id: u64,
    #[serde(default)]
    adult: bool,
    title: String,
    original_title: Option<String>,
    overview: Option<String>,
    tagline: Option<String>,
    release_date: Option<String>,
    runtime: Option<i64>,
    status: Option<String>,
    homepage: Option<String>,
    budget: Option<u64>,
    revenue: Option<u64>,
    belongs_to_collection: Option<TmdbCollection>,
    vote_average: Option<f64>,
    vote_count: Option<i64>,
    original_language: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    #[serde(default)]
    genres: Vec<TmdbGenre>,
    #[serde(default)]
    production_countries: Vec<TmdbCountry>,
    #[serde(default)]
    production_companies: Vec<TmdbCompany>,
    external_ids: Option<TmdbExternalIds>,
    credits: Option<TmdbCredits>,
    images: Option<TmdbImages>,
    release_dates: Option<TmdbReleaseDatesWrap>,
    translations: Option<TmdbTranslationsWrap>,
}

#[derive(Deserialize)]
struct TmdbNextEpisode {
    air_date: Option<String>,
    season_number: Option<i32>,
    episode_number: Option<i32>,
}

#[derive(Deserialize)]
struct TmdbSeasonSummary {
    season_number: i32,
    name: Option<String>,
    overview: Option<String>,
    air_date: Option<String>,
    episode_count: Option<u32>,
    poster_path: Option<String>,
}

#[derive(Deserialize)]
struct TmdbTvDetail {
    id: u64,
    #[serde(default)]
    adult: bool,
    name: String,
    original_name: Option<String>,
    overview: Option<String>,
    tagline: Option<String>,
    first_air_date: Option<String>,
    last_air_date: Option<String>,
    status: Option<String>,
    #[serde(default)]
    in_production: bool,
    #[serde(rename = "type")]
    series_type: Option<String>,
    homepage: Option<String>,
    number_of_seasons: Option<u32>,
    number_of_episodes: Option<u32>,
    next_episode_to_air: Option<TmdbNextEpisode>,
    #[serde(default)]
    episode_run_time: Vec<i64>,
    vote_average: Option<f64>,
    vote_count: Option<i64>,
    original_language: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    #[serde(default)]
    genres: Vec<TmdbGenre>,
    #[serde(default)]
    origin_country: Vec<String>,
    #[serde(default)]
    production_countries: Vec<TmdbCountry>,
    #[serde(default)]
    production_companies: Vec<TmdbCompany>,
    #[serde(default)]
    networks: Vec<TmdbCompany>,
    #[serde(default)]
    created_by: Vec<TmdbCreator>,
    #[serde(default)]
    seasons: Vec<TmdbSeasonSummary>,
    external_ids: Option<TmdbExternalIds>,
    credits: Option<TmdbCredits>,
    images: Option<TmdbImages>,
    content_ratings: Option<TmdbContentRatingsWrap>,
    translations: Option<TmdbTranslationsWrap>,
}

#[derive(Deserialize)]
struct TmdbSeasonDetail {
    season_number: i32,
    name: Option<String>,
    overview: Option<String>,
    air_date: Option<String>,
    poster_path: Option<String>,
    #[serde(default)]
    episodes: Vec<TmdbEpisodeDetail>,
}

#[derive(Deserialize)]
struct TmdbEpisodeDetail {
    season_number: i32,
    episode_number: i32,
    name: Option<String>,
    overview: Option<String>,
    air_date: Option<String>,
    runtime: Option<i64>,
    vote_average: Option<f64>,
    vote_count: Option<i64>,
    still_path: Option<String>,
}

// ---------------------------------------------------------------------------
// Language Fallback & Helpers
// ---------------------------------------------------------------------------

fn build_image_language_param(chain: &[String]) -> String {
    let mut langs: Vec<String> = Vec::new();
    for tag in chain {
        if tag.eq_ignore_ascii_case("original") {
            continue;
        }
        if let Some(iso) = host::resolve_locale(tag).and_then(|l| l.iso639_1)
            && !langs.iter().any(|l| l.eq_ignore_ascii_case(&iso))
        {
            langs.push(iso);
        }
    }
    if !langs.iter().any(|l| l == "en") {
        langs.push("en".to_owned());
    }
    langs.push("null".to_owned());
    langs.join(",")
}

/// Finds the best translation entry matching a single requested locale tag.
fn find_translation_for_tag<'a>(
    entries: &'a [TmdbTranslationEntry],
    tag: &str,
    original_lang: Option<&str>,
) -> Option<&'a TmdbTranslationEntry> {
    if tag.eq_ignore_ascii_case("original") {
        let orig_iso = original_lang
            .and_then(host::resolve_locale)
            .and_then(|l| l.iso639_1);
        let iso = orig_iso.as_deref().or(original_lang)?;
        return entries
            .iter()
            .find(|e| e.iso_639_1.eq_ignore_ascii_case(iso));
    }

    let loc = host::resolve_locale(tag)?;
    let iso1 = loc.iso639_1.as_deref()?;
    // 1. Exact (iso_639_1, region) match (crucial for zh-CN vs zh-TW/zh-HK)
    if let Some(region) = loc.region.as_deref()
        && let Some(found) = entries.iter().find(|e| {
            e.iso_639_1.eq_ignore_ascii_case(iso1) && e.iso_3166_1.eq_ignore_ascii_case(region)
        })
    {
        return Some(found);
    }
    // 2. Script-guided region fallback for Chinese (zh-Hans -> CN/SG, zh-Hant -> TW/HK)
    if iso1 == "zh" {
        let preferred_regions: &[&str] = match loc.script.as_deref() {
            Some("Hant") => &["TW", "HK", "MO"],
            _ => &["CN", "SG"],
        };
        for r in preferred_regions {
            if let Some(found) = entries.iter().find(|e| {
                e.iso_639_1.eq_ignore_ascii_case("zh") && e.iso_3166_1.eq_ignore_ascii_case(r)
            }) {
                return Some(found);
            }
        }
        return None;
    }
    // 3. Language-only fallback for non-Chinese locales
    entries
        .iter()
        .find(|e| e.iso_639_1.eq_ignore_ascii_case(iso1))
}

/// Returns true when `tag` matches the work's own original language (and Chinese script region,
/// so a Simplified Chinese work doesn't fall back to `zh-TW` when TMDB leaves its `zh-CN`
/// translation title blank to avoid duplicating `original_title`).
fn tag_matches_original(tag: &str, original_lang: Option<&str>, countries: &[String]) -> bool {
    let Some(orig_raw) = original_lang.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(tag_loc) = host::resolve_locale(tag) else {
        return false;
    };
    let Some(tag_iso) = tag_loc.iso639_1.as_deref() else {
        return false;
    };

    if tag_iso == "zh" {
        let is_tag_trad = tag_loc.script.as_deref() == Some("Hant")
            || matches!(tag_loc.region.as_deref(), Some("TW" | "HK" | "MO"));
        let orig_lower = orig_raw.to_ascii_lowercase();
        let orig_is_cn_cantonese = orig_lower == "cn" || orig_lower == "yue";
        let orig_is_zh = orig_lower == "zh"
            || orig_lower.starts_with("zh-")
            || orig_lower.starts_with("zh_")
            || host::resolve_locale(orig_raw)
                .and_then(|l| l.iso639_1)
                .is_some_and(|i| i == "zh");
        if !orig_is_zh && !orig_is_cn_cantonese {
            return false;
        }
        if is_tag_trad {
            return orig_is_cn_cantonese
                || countries
                    .iter()
                    .any(|c| matches!(c.as_str(), "TW" | "HK" | "MO"));
        }
        // Simplified Chinese tag: match when the work originates from CN/SG (or has no region
        // info and isn't explicitly Cantonese `cn`/`yue`).
        return !orig_is_cn_cantonese
            && (countries.iter().any(|c| matches!(c.as_str(), "CN" | "SG"))
                || countries.is_empty());
    }

    let orig_iso = host::resolve_locale(orig_raw)
        .and_then(|l| l.iso639_1)
        .unwrap_or_else(|| orig_raw.to_ascii_lowercase());
    tag_iso.eq_ignore_ascii_case(&orig_iso)
}

/// Resolves localized `(title, overview, tagline)` by walking `chain` over TMDB's embedded
/// `translations` payload (zero extra HTTP calls), falling back to TMDB's top-level response fields.
fn pick_localized_fields(
    chain: &[String],
    translations: Option<&TmdbTranslationsWrap>,
    original_lang: Option<&str>,
    countries: &[String],
    fallback_title: &str,
    original_title: Option<&str>,
    fallback_overview: Option<String>,
    fallback_tagline: Option<String>,
    is_movie: bool,
) -> (String, Option<String>, Option<String>) {
    let entries = translations
        .map(|w| w.translations.as_slice())
        .unwrap_or(&[]);

    let mut picked_title: Option<String> = None;
    let mut picked_overview: Option<String> = None;
    let mut picked_tagline: Option<String> = None;

    for tag in chain {
        if tag.eq_ignore_ascii_case("original") {
            if picked_title.is_none() {
                picked_title = original_title.and_then(non_empty_str);
            }
        }
        if let Some(entry) = find_translation_for_tag(entries, tag, original_lang) {
            if picked_title.is_none() {
                let raw = if is_movie {
                    entry.data.title.as_deref()
                } else {
                    entry.data.name.as_deref()
                };
                picked_title = raw.and_then(non_empty_str);
            }
            if picked_overview.is_none() {
                picked_overview = entry.data.overview.as_deref().and_then(non_empty_str);
            }
            if picked_tagline.is_none() {
                picked_tagline = entry.data.tagline.as_deref().and_then(non_empty_str);
            }
        }
        // TMDB leaves the native-language translation's title/name empty when it equals
        // `original_title`/`original_name`. Adopt `original_title` at this step instead of
        // falling through to a secondary locale (e.g. `zh-TW` overwriting Simplified `zh-CN`).
        if picked_title.is_none() && tag_matches_original(tag, original_lang, countries) {
            picked_title = original_title.and_then(non_empty_str);
        }
        if picked_title.is_some() && picked_overview.is_some() && picked_tagline.is_some() {
            break;
        }
    }

    let title = picked_title
        .or_else(|| non_empty_str(fallback_title))
        .or_else(|| original_title.and_then(non_empty_str))
        .unwrap_or_default();
    let overview = picked_overview.or_else(|| non_empty(fallback_overview));
    let tagline = picked_tagline.or_else(|| non_empty(fallback_tagline));
    (title, overview, tagline)
}

fn select_logo(cfg: &TmdbConfig, images: Option<&TmdbImages>, chain: &[String]) -> Option<String> {
    let logos = &images?.logos;
    if logos.is_empty() {
        return None;
    }
    let preferred_isos: Vec<String> = chain
        .iter()
        .filter(|t| !t.eq_ignore_ascii_case("original"))
        .filter_map(|t| host::resolve_locale(t).and_then(|l| l.iso639_1))
        .collect();

    let score_logo = |img: &TmdbImageAsset| -> (usize, i32) {
        let lang_rank = match img.iso_639_1.as_deref() {
            Some(l) => {
                if let Some(pos) = preferred_isos
                    .iter()
                    .position(|p| p.eq_ignore_ascii_case(l))
                {
                    preferred_isos.len() + 3 - pos
                } else if l.eq_ignore_ascii_case("en") {
                    2
                } else {
                    0
                }
            }
            None => 1,
        };
        (lang_rank, (img.vote_average * 100.0) as i32)
    };
    let best = logos.iter().max_by_key(|img| score_logo(img))?;
    cfg.image_url("original", Some(&best.file_path))
}

fn collect_tmdb_artworks(
    cfg: &TmdbConfig,
    images: Option<&TmdbImages>,
    primary_poster_path: Option<&str>,
    primary_backdrop_path: Option<&str>,
    chain: &[String],
) -> Vec<ScrapedArtwork> {
    let preferred_isos: Vec<String> = chain
        .iter()
        .filter(|t| !t.eq_ignore_ascii_case("original"))
        .filter_map(|t| host::resolve_locale(t).and_then(|l| l.iso639_1))
        .collect();

    let lang_rank_for = |iso: Option<&str>, prefer_clean: bool| -> usize {
        match iso {
            None => {
                if prefer_clean {
                    preferred_isos.len() + 4
                } else {
                    1
                }
            }
            Some(l) => {
                if let Some(pos) = preferred_isos
                    .iter()
                    .position(|p| p.eq_ignore_ascii_case(l))
                {
                    preferred_isos.len() + 3 - pos
                } else if l.eq_ignore_ascii_case("en") {
                    2
                } else {
                    0
                }
            }
        }
    };

    let mut out: Vec<ScrapedArtwork> = Vec::new();
    let mut push_unique = |item: ScrapedArtwork| {
        if !out.iter().any(|e| e.kind == item.kind && e.url == item.url) {
            out.push(item);
        }
    };

    // Always place TMDB's official default poster and backdrop FIRST so the primary cover matches
    // TMDB's canonical page, preserving intrinsic width/height/language/score from `images` when present.
    if let Some(primary_bp) = primary_backdrop_path
        && let Some(url) = cfg.image_url("original", Some(primary_bp))
    {
        let matched = images.and_then(|imgs| {
            imgs.backdrops
                .iter()
                .find(|img| img.file_path == primary_bp)
        });
        push_unique(ScrapedArtwork {
            kind: ArtworkKind::Backdrop,
            url,
            width: matched.and_then(|m| m.width.filter(|&w| w > 0)),
            height: matched.and_then(|m| m.height.filter(|&h| h > 0)),
            language: matched.and_then(|m| m.iso_639_1.clone().filter(|s| !s.trim().is_empty())),
            score: matched.map(|m| m.vote_average),
            fetch_auth: None,
        });
    }
    if let Some(primary_pp) = primary_poster_path
        && let Some(url) = cfg.image_url("original", Some(primary_pp))
    {
        let matched = images.and_then(|imgs| {
            imgs.posters
                .iter()
                .find(|img| img.file_path == primary_pp)
        });
        push_unique(ScrapedArtwork {
            kind: ArtworkKind::Poster,
            url,
            width: matched.and_then(|m| m.width.filter(|&w| w > 0)),
            height: matched.and_then(|m| m.height.filter(|&h| h > 0)),
            language: matched.and_then(|m| m.iso_639_1.clone().filter(|s| !s.trim().is_empty())),
            score: matched.map(|m| m.vote_average),
            fetch_auth: None,
        });
    }

    if let Some(imgs) = images {
        let mut backdrops: Vec<&TmdbImageAsset> = imgs.backdrops.iter().collect();
        backdrops.sort_by(|a, b| {
            let ka = (
                lang_rank_for(a.iso_639_1.as_deref(), true),
                a.width.unwrap_or(0) >= 1920,
                (a.vote_average * 100.0) as i64,
                a.vote_count,
                a.width.unwrap_or(0),
            );
            let kb = (
                lang_rank_for(b.iso_639_1.as_deref(), true),
                b.width.unwrap_or(0) >= 1920,
                (b.vote_average * 100.0) as i64,
                b.vote_count,
                b.width.unwrap_or(0),
            );
            kb.cmp(&ka)
        });
        for img in backdrops.into_iter().take(8) {
            if let Some(url) = cfg.image_url("original", Some(&img.file_path)) {
                push_unique(ScrapedArtwork {
                    kind: ArtworkKind::Backdrop,
                    url,
                    width: img.width.filter(|&w| w > 0),
                    height: img.height.filter(|&h| h > 0),
                    language: img.iso_639_1.clone().filter(|s| !s.trim().is_empty()),
                    score: Some(img.vote_average),
                    fetch_auth: None,
                });
            }
        }

        let mut posters: Vec<&TmdbImageAsset> = imgs.posters.iter().collect();
        posters.sort_by(|a, b| {
            let ka = (
                lang_rank_for(a.iso_639_1.as_deref(), false),
                (a.vote_average * 100.0) as i64,
                a.vote_count,
                a.width.unwrap_or(0),
            );
            let kb = (
                lang_rank_for(b.iso_639_1.as_deref(), false),
                (b.vote_average * 100.0) as i64,
                b.vote_count,
                b.width.unwrap_or(0),
            );
            kb.cmp(&ka)
        });
        for img in posters.iter().copied().take(4) {
            if let Some(url) = cfg.image_url("original", Some(&img.file_path)) {
                push_unique(ScrapedArtwork {
                    kind: ArtworkKind::Poster,
                    url,
                    width: img.width.filter(|&w| w > 0),
                    height: img.height.filter(|&h| h > 0),
                    language: img.iso_639_1.clone().filter(|s| !s.trim().is_empty()),
                    score: Some(img.vote_average),
                    fetch_auth: None,
                });
            }
        }
        let mut clean_posters: Vec<&TmdbImageAsset> = imgs
            .posters
            .iter()
            .filter(|img| img.iso_639_1.as_deref().is_none_or(|s| s.trim().is_empty()))
            .collect();
        clean_posters.sort_by(|a, b| {
            let ka = (
                (a.vote_average * 100.0) as i64,
                a.vote_count,
                a.width.unwrap_or(0),
            );
            let kb = (
                (b.vote_average * 100.0) as i64,
                b.vote_count,
                b.width.unwrap_or(0),
            );
            kb.cmp(&ka)
        });
        for img in clean_posters.into_iter().take(4) {
            if let Some(url) = cfg.image_url("original", Some(&img.file_path)) {
                push_unique(ScrapedArtwork {
                    kind: ArtworkKind::Poster,
                    url,
                    width: img.width.filter(|&w| w > 0),
                    height: img.height.filter(|&h| h > 0),
                    language: None,
                    score: Some(img.vote_average),
                    fetch_auth: None,
                });
            }
        }

        let mut logos: Vec<&TmdbImageAsset> = imgs.logos.iter().collect();
        logos.sort_by(|a, b| {
            let ka = (
                lang_rank_for(a.iso_639_1.as_deref(), false),
                (a.vote_average * 100.0) as i64,
                a.width.unwrap_or(0),
            );
            let kb = (
                lang_rank_for(b.iso_639_1.as_deref(), false),
                (b.vote_average * 100.0) as i64,
                b.width.unwrap_or(0),
            );
            kb.cmp(&ka)
        });
        for img in logos.into_iter().take(4) {
            if let Some(url) = cfg.image_url("original", Some(&img.file_path)) {
                push_unique(ScrapedArtwork {
                    kind: ArtworkKind::Logo,
                    url,
                    width: img.width.filter(|&w| w > 0),
                    height: img.height.filter(|&h| h > 0),
                    language: img.iso_639_1.clone().filter(|s| !s.trim().is_empty()),
                    score: Some(img.vote_average),
                    fetch_auth: None,
                });
            }
        }
    }

    out
}

fn select_movie_cert(wrap: Option<&TmdbReleaseDatesWrap>) -> Option<String> {
    let list = &wrap?.results;
    for pref in ["CN", "US", "GB", "JP"] {
        if let Some(country) = list
            .iter()
            .find(|c| c.iso_3166_1.eq_ignore_ascii_case(pref))
        {
            for rd in &country.release_dates {
                if let Some(cert) = rd
                    .certification
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(cert.to_owned());
                }
            }
        }
    }
    for country in list {
        for rd in &country.release_dates {
            if let Some(cert) = rd
                .certification
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(cert.to_owned());
            }
        }
    }
    None
}

fn select_tv_cert(wrap: Option<&TmdbContentRatingsWrap>) -> Option<String> {
    let list = &wrap?.results;
    for pref in ["CN", "US", "GB", "JP"] {
        if let Some(item) = list
            .iter()
            .find(|c| c.iso_3166_1.eq_ignore_ascii_case(pref))
        {
            let trimmed = item.rating.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    list.iter()
        .map(|c| c.rating.trim())
        .find(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn map_crew_job(job: &str) -> Option<CreditRole> {
    match job.trim() {
        "Director" => Some(CreditRole::Director),
        "Writer" | "Screenplay" | "Story" | "Teleplay" => Some(CreditRole::Writer),
        "Creator" | "Showrunner" => Some(CreditRole::Creator),
        "Producer" | "Executive Producer" => Some(CreditRole::Producer),
        "Original Music Composer" | "Composer" => Some(CreditRole::Composer),
        "Director of Photography" => Some(CreditRole::Cinematographer),
        "Editor" => Some(CreditRole::Editor),
        _ => None,
    }
}

fn extract_credits(
    cfg: &TmdbConfig,
    credits: Option<TmdbCredits>,
    creators: &[TmdbCreator],
) -> Vec<ScrapedCredit> {
    let mut out = Vec::new();
    for creator in creators.iter().take(6) {
        if let Some(name) = non_empty_str(&creator.name) {
            out.push(ScrapedCredit {
                name,
                role: CreditRole::Creator,
                character: None,
                original_name: non_empty(creator.original_name.clone()),
                external_ids: creator.id.filter(|id| *id > 0).map(|id| ExternalId {
                    namespace: "tmdb".into(),
                    value: id.to_string(),
                }).into_iter().collect(),
                profile_url: cfg.image_url("w185", creator.profile_path.as_deref()),
                profile_fetch_auth: None,
            });
        }
    }
    let Some(credits) = credits else {
        return out;
    };
    for actor in credits.cast.into_iter().take(20) {
        out.push(ScrapedCredit {
            name: actor.name,
            role: CreditRole::Actor,
            character: non_empty(actor.character),
            original_name: non_empty(actor.original_name),
            external_ids: actor.id.filter(|id| *id > 0).map(|id| ExternalId {
                namespace: "tmdb".into(),
                value: id.to_string(),
            }).into_iter().collect(),
            profile_url: cfg.image_url("w185", actor.profile_path.as_deref()),
            profile_fetch_auth: None,
        });
    }
    let mut crew_added = 0usize;
    for crew in credits.crew {
        if crew_added >= 20 {
            break;
        }
        let Some(role) = crew.job.as_deref().and_then(map_crew_job) else {
            continue;
        };
        out.push(ScrapedCredit {
            name: crew.name,
            role,
            character: None,
            original_name: non_empty(crew.original_name),
            external_ids: crew.id.filter(|id| *id > 0).map(|id| ExternalId {
                namespace: "tmdb".into(),
                value: id.to_string(),
            }).into_iter().collect(),
            profile_url: cfg.image_url("w185", crew.profile_path.as_deref()),
            profile_fetch_auth: None,
        });
        crew_added += 1;
    }
    out
}

fn map_tv_status(status: Option<&str>, in_production: bool, has_next_ep: bool) -> SeriesStatus {
    match status.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("returning series") => {
            if has_next_ep || in_production {
                SeriesStatus::Airing
            } else {
                SeriesStatus::Hiatus
            }
        }
        Some("in production") | Some("pilot") => SeriesStatus::InProduction,
        Some("planned") => SeriesStatus::Planned,
        Some("ended") => SeriesStatus::Ended,
        Some("canceled") | Some("cancelled") => SeriesStatus::Canceled,
        _ => {
            if has_next_ep {
                SeriesStatus::Airing
            } else {
                SeriesStatus::Unknown
            }
        }
    }
}

fn unique_match(resp: FindResp, kind: MediaKind) -> Result<Option<u64>, ExtensionError> {
    let results = match kind {
        MediaKind::Movie => resp.movie_results,
        MediaKind::Tv => resp.tv_results,
    };
    match results.as_slice() {
        [] => Ok(None),
        [item] if item.id > 0 => Ok(Some(item.id)),
        _ => Err(err_invalid("Ambiguous or invalid TMDB Find result")),
    }
}

fn supported(kind: MediaKind, ns: &str) -> bool {
    matches!(ns, "tmdb" | "imdb") || (kind == MediaKind::Tv && ns == "tvdb")
}

fn merge_id(ids: &mut Vec<ExternalId>, ns: &str, value: &str) -> Result<(), ExtensionError> {
    let valid = if ns == "imdb" {
        value.strip_prefix("tt").is_some_and(|n| {
            n.len() >= 7 && n.bytes().all(|b| b.is_ascii_digit()) && !n.trim_matches('0').is_empty()
        })
    } else {
        value
            .parse::<u64>()
            .is_ok_and(|n| n > 0 && n.to_string() == value)
    };
    if !valid {
        return Err(err_invalid("Invalid external ID"));
    }
    if let Some(existing) = ids.iter().find(|id| id.namespace == ns) {
        if existing.value != value {
            return Err(err_invalid("Conflicting external IDs"));
        }
    } else {
        ids.push(ExternalId {
            namespace: ns.into(),
            value: value.into(),
        });
    }
    Ok(())
}

fn resolve_inputs(
    cfg: &TmdbConfig,
    kind: MediaKind,
    inputs: &[ExternalId],
) -> Result<Option<(u64, Vec<ExternalId>)>, ExtensionError> {
    let mut confirmed = Vec::new();
    let mut found = None;
    for input in inputs {
        let ns = input.namespace.to_ascii_lowercase();
        if !supported(kind, &ns) {
            continue;
        }
        let value = input.value.trim();
        let value = if ns == "tmdb" {
            value
                .strip_prefix("tmdb:")
                .or_else(|| value.strip_prefix("tmdb-"))
                .unwrap_or(value)
        } else {
            value
        };
        merge_id(&mut confirmed, &ns, value)?;
    }
    for input in &confirmed {
        let id = if input.namespace == "tmdb" {
            input
                .value
                .parse()
                .map_err(|_| err_invalid("Invalid TMDB ID"))?
        } else {
            let resp = tmdb_get(
                cfg,
                &format!("/find/{}", input.value),
                &[("external_source", format!("{}_id", input.namespace))],
            )?;
            let Some(id) = unique_match(resp, kind)? else {
                return Ok(None);
            };
            id
        };
        if found.replace(id).is_some_and(|old| old != id) {
            return Err(err_invalid("Conflicting TMDB matches"));
        }
    }
    Ok(found.map(|id| (id, confirmed)))
}

fn detail_ids(
    kind: MediaKind,
    expected: u64,
    actual: u64,
    ext: Option<&TmdbExternalIds>,
) -> Result<Vec<ExternalId>, ExtensionError> {
    if expected != actual || ext.and_then(|e| e.id).is_some_and(|id| id != expected) {
        return Err(err_invalid("Mismatched TMDB response ID"));
    }
    let mut ids = Vec::new();
    merge_id(&mut ids, "tmdb", &actual.to_string())?;
    if let Some(imdb) = ext
        .and_then(|e| e.imdb_id.as_deref())
        .filter(|s| !s.is_empty())
    {
        merge_id(&mut ids, "imdb", imdb)?;
    }
    if kind == MediaKind::Tv
        && let Some(tvdb) = ext.and_then(|e| e.tvdb_id)
    {
        merge_id(&mut ids, "tvdb", &tvdb.to_string())?;
    }
    Ok(ids)
}

fn person_id(source: &ExternalId) -> Result<u64, ExtensionError> {
    if source.namespace == "tmdb" && source.value.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(id @ 1..) = source.value.parse::<u64>() {
            return Ok(id);
        }
    }
    Err(err_invalid("Invalid TMDB person ID"))
}

fn imdb_person_id(value: &str) -> Result<ExternalId, ExtensionError> {
    if !value.strip_prefix("nm").is_some_and(|digits| {
        digits.len() >= 7 && digits.bytes().all(|b| b.is_ascii_digit()) && !digits.trim_matches('0').is_empty()
    }) {
        return Err(err_invalid("Invalid IMDb person ID"));
    }
    Ok(ExternalId { namespace: "imdb".into(), value: value.into() })
}

#[derive(Deserialize)]
struct TmdbPerson {
    id: u64,
    name: String,
    original_name: Option<String>,
    also_known_as: Option<Vec<String>>,
    biography: Option<String>,
    gender: Option<u8>,
    birthday: Option<String>,
    deathday: Option<String>,
    place_of_birth: Option<String>,
    profile_path: Option<String>,
    homepage: Option<String>,
    known_for_department: Option<String>,
    imdb_id: Option<String>,
}

impl PersonScraperGuest for TmdbScraper {
    fn get_person_details(source: ExternalId, languages: Vec<String>) -> Result<ScrapedPerson, ExtensionError> {
        let id = person_id(&source)?;
        let cfg = load_config_strict()?;
        let language = cfg.primary_api_lang(&cfg.effective_chain(&languages));
        let p: TmdbPerson = tmdb_get(&cfg, &format!("/person/{id}"), &[("language", language.clone())])?;
        if p.id != id || p.name.trim().is_empty() {
            return Err(err_invalid("Invalid TMDB person response"));
        }
        let mut external_ids = vec![source];
        if let Some(imdb) = non_empty(p.imdb_id) {
            external_ids.push(imdb_person_id(&imdb)?);
        }
        let biography = non_empty(p.biography);
        Ok(ScrapedPerson {
            external_ids,
            external_links: vec![],
            biography_language: biography.as_ref().map(|_| language.clone()),
            localized_names: vec![(language, p.name.clone())],
            name: p.name,
            original_name: non_empty(p.original_name),
            aliases: p.also_known_as.unwrap_or_default().into_iter().filter_map(|s| non_empty_str(&s)).collect(),
            biography,
            gender: match p.gender {
                Some(1) => Some("female".into()),
                Some(2) => Some("male".into()),
                Some(3) => Some("non_binary".into()),
                _ => None,
            },
            birthday: non_empty(p.birthday),
            deathday: non_empty(p.deathday),
            place_of_birth: non_empty(p.place_of_birth),
            profile_url: cfg.image_url("w500", p.profile_path.as_deref()),
            profile_fetch_auth: None,
            homepage: non_empty(p.homepage),
            known_for_department: non_empty(p.known_for_department),
        })
    }
}

impl IdentityGuest for TmdbScraper {
    fn resolve_person(query: PersonIdentityQuery) -> Result<Vec<ExternalId>, ExtensionError> {
        match query.source.namespace.as_str() {
            "tmdb" if query.targets.iter().any(|t| t == "imdb") => {
                let id = person_id(&query.source)?;
                let ext: TmdbExternalIds = tmdb_get(&load_config_strict()?, &format!("/person/{id}/external_ids"), &[])?;
                if ext.id != Some(id) {
                    return Err(err_invalid("Mismatched TMDB person ID"));
                }
                non_empty(ext.imdb_id).iter().map(|v| imdb_person_id(v)).collect()
            }
            "imdb" if query.targets.iter().any(|t| t == "tmdb") => {
                #[derive(Deserialize)]
                struct People { person_results: Vec<FindItem> }
                let imdb = imdb_person_id(&query.source.value)?;
                let people: People = tmdb_get(&load_config_strict()?, &format!("/find/{}", imdb.value), &[("external_source", "imdb_id".into())])?;
                match people.person_results.as_slice() {
                    [] => Ok(vec![]),
                    [item] if item.id > 0 => Ok(vec![ExternalId { namespace: "tmdb".into(), value: item.id.to_string() }]),
                    _ => Err(err_invalid("Ambiguous or invalid TMDB person result")),
                }
            }
            _ => Ok(vec![]),
        }
    }

    fn resolve(query: IdentityQuery) -> Result<Vec<ExternalId>, ExtensionError> {
        let ns = query.source.namespace.to_ascii_lowercase();
        let wants = |target: &str| target != ns && query.targets.iter().any(|t| t == target);
        if !supported(query.kind, &ns)
            || !query
                .targets
                .iter()
                .any(|t| supported(query.kind, t) && wants(t))
        {
            return Ok(vec![]);
        }
        let cfg = load_config_strict()?;
        let Some((id, mut ids)) = resolve_inputs(&cfg, query.kind, &[query.source])? else {
            return Ok(vec![]);
        };
        if wants("imdb") || (query.kind == MediaKind::Tv && wants("tvdb")) {
            let path = match query.kind {
                MediaKind::Movie => "movie",
                MediaKind::Tv => "tv",
            };
            let ext: TmdbExternalIds = tmdb_get(&cfg, &format!("/{path}/{id}/external_ids"), &[])?;
            let actual = ext
                .id
                .ok_or_else(|| err_invalid("Missing TMDB response ID"))?;
            for item in detail_ids(query.kind, id, actual, Some(&ext))? {
                merge_id(&mut ids, &item.namespace, &item.value)?;
            }
        } else {
            merge_id(&mut ids, "tmdb", &id.to_string())?;
        }
        ids.retain(|item| wants(&item.namespace));
        Ok(ids)
    }
}

fn fetch_season_detail(
    cfg: &TmdbConfig,
    tmdb_id: u64,
    season_number: i32,
    lang: &str,
) -> Result<ScrapedSeason, ExtensionError> {
    let sd: TmdbSeasonDetail = tmdb_get(
        cfg,
        &format!("/tv/{tmdb_id}/season/{season_number}"),
        &[("language", lang.to_owned())],
    )?;
    let episodes: Vec<ScrapedEpisode> = sd
        .episodes
        .into_iter()
        .map(|e| ScrapedEpisode {
            season_number: e.season_number,
            episode_number: e.episode_number,
            absolute_number: None,
            title: non_empty(e.name).unwrap_or_else(|| format!("Episode {}", e.episode_number)),
            plot: non_empty(e.overview),
            premiered: e.air_date.as_deref().and_then(normalize_date),
            runtime_seconds: e.runtime.filter(|&m| m > 0).map(|m| m * 60),
            rating: e.vote_average.filter(|&v| v > 0.0).map(|v| ScrapedRating {
                provider: "tmdb".to_owned(),
                value: (v * 10.0).round() / 10.0,
                max_value: Some(10.0),
                vote_count: e.vote_count.filter(|&vc| vc >= 0),
            }),
            still_url: cfg.image_url("w780", e.still_path.as_deref()),
            still_fetch_auth: None,
            custom_fields: Vec::new(),
            linked_movie_ids: Vec::new(),
            airs_before_season: None,
            airs_before_episode: None,
            airs_after_season: None,
        })
        .collect();
    let expected = Some(episodes.len() as u32);
    Ok(ScrapedSeason {
        season_number: sd.season_number,
        title: non_empty(sd.name).unwrap_or_else(|| format!("Season {}", sd.season_number)),
        plot: non_empty(sd.overview),
        premiered: sd.air_date.as_deref().and_then(normalize_date),
        expected_episode_count: expected,
        poster_url: cfg.image_url("w780", sd.poster_path.as_deref()),
        poster_fetch_auth: None,
        episodes,
        custom_fields: Vec::new(),
    })
}

fn fetch_movie_detail(
    cfg: &TmdbConfig,
    tmdb_id: u64,
    chain: &[String],
) -> Result<ScrapedMedia, ExtensionError> {
    let primary_lang = cfg.primary_api_lang(chain);
    let image_langs = build_image_language_param(chain);
    let detail: TmdbMovieDetail = tmdb_get(
        cfg,
        &format!("/movie/{tmdb_id}"),
        &[
            ("language", primary_lang),
            (
                "append_to_response",
                "credits,external_ids,release_dates,images,translations".to_owned(),
            ),
            ("include_image_language", image_langs),
        ],
    )?;

    let countries: Vec<String> = detail
        .production_countries
        .iter()
        .map(|c| c.iso_3166_1.trim().to_ascii_uppercase())
        .filter(|c| !c.is_empty())
        .collect();
    let (title, plot, tagline) = pick_localized_fields(
        chain,
        detail.translations.as_ref(),
        detail.original_language.as_deref(),
        &countries,
        &detail.title,
        detail.original_title.as_deref(),
        detail.overview,
        detail.tagline,
        true,
    );

    let genres: Vec<String> = detail
        .genres
        .iter()
        .filter_map(|g| {
            tmdb_movie_genre_key(g.id)
                .map(ToOwned::to_owned)
                .or_else(|| non_empty_str(&g.name))
        })
        .collect();
    let premiered = detail.release_date.as_deref().and_then(normalize_date);
    let release_year = premiered
        .as_deref()
        .and_then(parse_year)
        .or_else(|| detail.release_date.as_deref().and_then(parse_year));

    let mut external_ids = detail_ids(
        MediaKind::Movie,
        tmdb_id,
        detail.id,
        detail.external_ids.as_ref(),
    )?;

    if let Some(imdb) = detail.imdb_id.as_deref().filter(|id| !id.is_empty()) {
        merge_id(&mut external_ids, "imdb", imdb)?;
    }

    let mut ratings = Vec::new();
    if let Some(val) = detail.vote_average
        && val > 0.0
    {
        ratings.push(ScrapedRating {
            provider: "tmdb".to_owned(),
            value: (val * 10.0).round() / 10.0,
            max_value: Some(10.0),
            vote_count: detail.vote_count.filter(|&v| v >= 0),
        });
    }

    let mut custom_fields = Vec::new();
    if let Some(status) = non_empty(detail.status) {
        custom_fields.push(CustomField {
            key: "tmdb_status".to_owned(),
            label: None,
            value: status,
            kind: Some(CustomFieldKind::Badge),
        });
    }
    if let Some(budget) = detail.budget.filter(|&b| b > 0) {
        custom_fields.push(CustomField {
            key: "budget".to_owned(),
            label: None,
            value: budget.to_string(),
            kind: Some(CustomFieldKind::Number),
        });
    }
    if let Some(revenue) = detail.revenue.filter(|&r| r > 0) {
        custom_fields.push(CustomField {
            key: "revenue".to_owned(),
            label: None,
            value: revenue.to_string(),
            kind: Some(CustomFieldKind::Number),
        });
    }
    if let Some(coll) = detail.belongs_to_collection {
        custom_fields.push(CustomField {
            key: "collection".to_owned(),
            label: None,
            value: coll.name,
            kind: Some(CustomFieldKind::Text),
        });
    }
    if let Some(hp) = non_empty(detail.homepage) {
        custom_fields.push(CustomField {
            key: "homepage".to_owned(),
            label: None,
            value: hp,
            kind: Some(CustomFieldKind::Url),
        });
    }

    let logo_url = select_logo(cfg, detail.images.as_ref(), chain);
    let content_rating = select_movie_cert(detail.release_dates.as_ref());

    Ok(ScrapedMedia {
        kind: MediaKind::Movie,
        primary_external_id: detail.id.to_string(),
        title,
        original_title: non_empty(detail.original_title),
        plot,
        outline: tagline.clone(),
        tagline,
        release_year,
        premiered,
        runtime_seconds: detail.runtime.filter(|&m| m > 0).map(|m| m * 60),
        content_rating,
        genres,
        tags: if detail.adult {
            vec!["18+".to_owned()]
        } else {
            Vec::new()
        },
        countries,
        original_language: non_empty(detail.original_language),
        studios: detail
            .production_companies
            .into_iter()
            .take(5)
            .map(|c| c.name)
            .collect(),
        ratings,
        external_ids,
        credits: extract_credits(cfg, detail.credits, &[]),
        poster_url: cfg.image_url("original", detail.poster_path.as_deref()),
        backdrop_url: cfg.image_url("original", detail.backdrop_path.as_deref()),
        artworks: collect_tmdb_artworks(
            cfg,
            detail.images.as_ref(),
            detail.poster_path.as_deref(),
            detail.backdrop_path.as_deref(),
            chain,
        ),
        logo_url,
        status: None,
        total_seasons: None,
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

fn fetch_tv_detail(
    cfg: &TmdbConfig,
    tmdb_id: u64,
    season_num: Option<i32>,
    episode_num: Option<i32>,
    chain: &[String],
) -> Result<ScrapedMedia, ExtensionError> {
    let primary_lang = cfg.primary_api_lang(chain);
    let image_langs = build_image_language_param(chain);
    let detail: TmdbTvDetail = tmdb_get(
        cfg,
        &format!("/tv/{tmdb_id}"),
        &[
            ("language", primary_lang.clone()),
            (
                "append_to_response",
                "credits,external_ids,content_ratings,images,translations".to_owned(),
            ),
            ("include_image_language", image_langs),
        ],
    )?;

    let mut countries: Vec<String> = detail
        .origin_country
        .iter()
        .map(|c| c.trim().to_ascii_uppercase())
        .filter(|c| !c.is_empty())
        .collect();
    if countries.is_empty() {
        countries = detail
            .production_countries
            .iter()
            .map(|c| c.iso_3166_1.trim().to_ascii_uppercase())
            .filter(|c| !c.is_empty())
            .collect();
    }
    let (title, plot, tagline) = pick_localized_fields(
        chain,
        detail.translations.as_ref(),
        detail.original_language.as_deref(),
        &countries,
        &detail.name,
        detail.original_name.as_deref(),
        detail.overview,
        detail.tagline,
        false,
    );

    let genres: Vec<String> = detail
        .genres
        .iter()
        .filter_map(|g| {
            tmdb_tv_genre_key(g.id)
                .map(ToOwned::to_owned)
                .or_else(|| non_empty_str(&g.name))
        })
        .collect();
    let premiered = detail.first_air_date.as_deref().and_then(normalize_date);
    let release_year = premiered
        .as_deref()
        .and_then(parse_year)
        .or_else(|| detail.first_air_date.as_deref().and_then(parse_year));

    let external_ids = detail_ids(
        MediaKind::Tv,
        tmdb_id,
        detail.id,
        detail.external_ids.as_ref(),
    )?;

    let mut ratings = Vec::new();
    if let Some(val) = detail.vote_average
        && val > 0.0
    {
        ratings.push(ScrapedRating {
            provider: "tmdb".to_owned(),
            value: (val * 10.0).round() / 10.0,
            max_value: Some(10.0),
            vote_count: detail.vote_count.filter(|&v| v >= 0),
        });
    }

    let next_air_date = detail
        .next_episode_to_air
        .as_ref()
        .and_then(|n| n.air_date.as_deref())
        .and_then(normalize_date);
    let series_status = map_tv_status(
        detail.status.as_deref(),
        detail.in_production,
        next_air_date.is_some(),
    );

    let mut seasons_guide: Vec<ScrapedSeason> = detail
        .seasons
        .iter()
        .map(|s| ScrapedSeason {
            season_number: s.season_number,
            title: non_empty(s.name.clone())
                .unwrap_or_else(|| format!("Season {}", s.season_number)),
            plot: non_empty(s.overview.clone()),
            premiered: s.air_date.as_deref().and_then(normalize_date),
            expected_episode_count: s.episode_count,
            poster_url: cfg.image_url("w780", s.poster_path.as_deref()),
            poster_fetch_auth: None,
            episodes: Vec::new(),
            custom_fields: Vec::new(),
        })
        .collect();

    let requested_season = season_num.or(if episode_num.is_some() { Some(1) } else { None });

    // Decide which seasons to fetch eagerly (capped to at most 2 HTTP calls so long-running
    // 20+ season shows never trigger a request storm; older seasons load lazily via
    // `get_season_episodes`).
    let mut eager_seasons: Vec<i32> = Vec::new();
    if let Some(sn) = requested_season {
        eager_seasons.push(sn);
    }
    let is_active_show = matches!(
        series_status,
        SeriesStatus::Airing | SeriesStatus::InProduction | SeriesStatus::Planned
    );
    let latest_regular_season = seasons_guide
        .iter()
        .filter(|s| s.season_number > 0)
        .map(|s| s.season_number)
        .max();
    if let Some(latest) = latest_regular_season
        && (is_active_show || requested_season.is_none())
        && !eager_seasons.contains(&latest)
        && eager_seasons.len() < 2
    {
        eager_seasons.push(latest);
    }

    let mut active_season: Option<ScrapedSeason> = None;
    let mut active_episode: Option<ScrapedEpisode> = None;

    for sn in eager_seasons {
        match fetch_season_detail(cfg, detail.id, sn, &primary_lang) {
            Ok(full_season) => {
                if requested_season == Some(sn) {
                    if let Some(en) = episode_num {
                        active_episode = full_season
                            .episodes
                            .iter()
                            .find(|e| e.episode_number == en)
                            .cloned()
                            .or_else(|| {
                                Some(ScrapedEpisode {
                                    season_number: sn,
                                    episode_number: en,
                                    absolute_number: None,
                                    title: format!("Episode {en}"),
                                    plot: None,
                                    premiered: None,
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
                            });
                    }
                    active_season = Some(full_season.clone());
                }
                if let Some(slot) = seasons_guide.iter_mut().find(|s| s.season_number == sn) {
                    *slot = full_season;
                } else {
                    seasons_guide.push(full_season);
                }
            }
            Err(_) if requested_season == Some(sn) => {
                active_season = seasons_guide
                    .iter()
                    .find(|s| s.season_number == sn)
                    .cloned()
                    .or_else(|| {
                        Some(ScrapedSeason {
                            season_number: sn,
                            title: format!("Season {sn}"),
                            plot: None,
                            premiered: None,
                            expected_episode_count: None,
                            poster_url: None,
                            poster_fetch_auth: None,
                            episodes: Vec::new(),
                            custom_fields: Vec::new(),
                        })
                    });
                if let Some(en) = episode_num {
                    active_episode = Some(ScrapedEpisode {
                        season_number: sn,
                        episode_number: en,
                        absolute_number: None,
                        title: format!("Episode {en}"),
                        plot: None,
                        premiered: None,
                        runtime_seconds: None,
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
            }
            Err(_) => {}
        }
    }

    let mut custom_fields = Vec::new();
    if let Some(status_raw) = non_empty(detail.status) {
        custom_fields.push(CustomField {
            key: "tmdb_status".to_owned(),
            label: None,
            value: status_raw,
            kind: Some(CustomFieldKind::Badge),
        });
    }
    if let Some(st) = non_empty(detail.series_type) {
        custom_fields.push(CustomField {
            key: "series_type".to_owned(),
            label: None,
            value: st,
            kind: Some(CustomFieldKind::Badge),
        });
    }
    if !detail.networks.is_empty() {
        let nets = detail
            .networks
            .iter()
            .take(5)
            .map(|n| n.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        custom_fields.push(CustomField {
            key: "networks".to_owned(),
            label: None,
            value: nets,
            kind: Some(CustomFieldKind::Text),
        });
    }
    if let Some(next) = &detail.next_episode_to_air
        && let (Some(s), Some(e)) = (next.season_number, next.episode_number)
    {
        custom_fields.push(CustomField {
            key: "next_episode_code".to_owned(),
            label: None,
            value: format!("S{s:02}E{e:02}"),
            kind: Some(CustomFieldKind::Badge),
        });
    }
    if let Some(hp) = non_empty(detail.homepage) {
        custom_fields.push(CustomField {
            key: "homepage".to_owned(),
            label: None,
            value: hp,
            kind: Some(CustomFieldKind::Url),
        });
    }

    let logo_url = select_logo(cfg, detail.images.as_ref(), chain);
    let content_rating = select_tv_cert(detail.content_ratings.as_ref());

    Ok(ScrapedMedia {
        kind: MediaKind::Tv,
        primary_external_id: detail.id.to_string(),
        title,
        original_title: non_empty(detail.original_name),
        plot,
        outline: tagline.clone(),
        tagline,
        release_year,
        premiered,
        runtime_seconds: detail
            .episode_run_time
            .first()
            .copied()
            .filter(|&m| m > 0)
            .map(|m| m * 60),
        content_rating,
        genres,
        tags: if detail.adult {
            vec!["18+".to_owned()]
        } else {
            Vec::new()
        },
        countries,
        original_language: non_empty(detail.original_language),
        studios: detail
            .production_companies
            .into_iter()
            .take(5)
            .map(|c| c.name)
            .collect(),
        ratings,
        external_ids,
        credits: extract_credits(cfg, detail.credits, &detail.created_by),
        poster_url: cfg.image_url("original", detail.poster_path.as_deref()),
        backdrop_url: cfg.image_url("original", detail.backdrop_path.as_deref()),
        artworks: collect_tmdb_artworks(
            cfg,
            detail.images.as_ref(),
            detail.poster_path.as_deref(),
            detail.backdrop_path.as_deref(),
            chain,
        ),
        logo_url,
        status: Some(series_status),
        total_seasons: detail.number_of_seasons,
        total_episodes: detail.number_of_episodes,
        last_aired_date: detail.last_air_date.as_deref().and_then(normalize_date),
        next_air_date,
        air_schedule: None,
        seasons: seasons_guide,
        season: active_season,
        episode: active_episode,
        custom_fields,
    })
}

fn search_movie_id(
    cfg: &TmdbConfig,
    title: &str,
    year: Option<i32>,
    lang: &str,
) -> Result<Option<u64>, ExtensionError> {
    let mut q = vec![
        ("query", title.to_owned()),
        ("language", lang.to_owned()),
        ("include_adult", cfg.include_adult.to_string()),
    ];
    if let Some(y) = year {
        q.push(("year", y.to_string()));
    }
    let resp: SearchResp<SearchMovieItem> = tmdb_get(cfg, "/search/movie", &q)?;
    if let Some(best) = resp.results.first() {
        return Ok(Some(best.id));
    }
    if year.is_some() {
        let q2 = vec![
            ("query", title.to_owned()),
            ("language", lang.to_owned()),
            ("include_adult", cfg.include_adult.to_string()),
        ];
        let resp2: SearchResp<SearchMovieItem> = tmdb_get(cfg, "/search/movie", &q2)?;
        return Ok(resp2.results.first().map(|m| m.id));
    }
    Ok(None)
}

fn search_tv_id(
    cfg: &TmdbConfig,
    title: &str,
    year: Option<i32>,
    lang: &str,
) -> Result<Option<u64>, ExtensionError> {
    let mut q = vec![
        ("query", title.to_owned()),
        ("language", lang.to_owned()),
        ("include_adult", cfg.include_adult.to_string()),
    ];
    if let Some(y) = year {
        q.push(("first_air_date_year", y.to_string()));
    }
    let resp: SearchResp<SearchTvItem> = tmdb_get(cfg, "/search/tv", &q)?;
    if let Some(best) = resp.results.first() {
        return Ok(Some(best.id));
    }
    if year.is_some() {
        let q2 = vec![
            ("query", title.to_owned()),
            ("language", lang.to_owned()),
            ("include_adult", cfg.include_adult.to_string()),
        ];
        let resp2: SearchResp<SearchTvItem> = tmdb_get(cfg, "/search/tv", &q2)?;
        return Ok(resp2.results.first().map(|t| t.id));
    }
    Ok(None)
}

struct TmdbScraper;

impl ExtensionGuest for TmdbScraper {
    fn health() -> Result<String, ExtensionError> {
        let cfg = load_config_strict()?;
        let resp: ConfigResp = tmdb_get(&cfg, "/configuration", &[])?;
        if resp.images.is_some() {
            Ok("ok (TMDB API reachable)".to_owned())
        } else {
            Ok("ok".to_owned())
        }
    }
}

#[derive(Deserialize)]
struct PopularPage {
    total_pages: u32,
    results: Vec<PopularEntry>,
}

#[derive(Deserialize)]
struct PopularEntry {
    id: std::num::NonZeroU64,
}

const CHARTS: [(&str, MediaKind, &str, &str); 2] = [
    (
        "popular_movies",
        MediaKind::Movie,
        "/movie/popular",
        "charts.popular_movies",
    ),
    (
        "popular_tv",
        MediaKind::Tv,
        "/tv/popular",
        "charts.popular_tv",
    ),
];

impl DiscoveryGuest for TmdbScraper {
    fn list_charts() -> Result<Vec<Chart>, ExtensionError> {
        Ok(CHARTS
            .into_iter()
            .map(|(id, kind, _, title_key)| Chart {
                id: id.to_owned(),
                title: t!(title_key),
                description: None,
                supported_kinds: vec![kind],
                provides_external_ids: vec!["tmdb".to_owned()],
            })
            .collect())
    }

    fn get_chart(id: String, limit: u32) -> Result<Vec<ChartItem>, ExtensionError> {
        let (_, kind, path, _) = CHARTS
            .into_iter()
            .find(|(key, ..)| *key == id)
            .ok_or_else(|| err_invalid(format!("Unknown TMDB chart: {id}")))?;
        if limit == 0 {
            return Ok(Vec::new());
        }

        let cfg = load_config_strict()?;
        let mut seen = std::collections::HashSet::new();
        let mut items = Vec::new();
        // TMDB rejects page numbers above 500 even when total_pages is larger.
        for page in 1..=500u32 {
            let data: PopularPage = tmdb_get(&cfg, path, &[("page", page.to_string())])?;
            if data.results.is_empty() {
                break;
            }
            for entry in data.results {
                if !seen.insert(entry.id) {
                    continue;
                }
                items.push(ChartItem {
                    kind,
                    external_ids: vec![ExternalId {
                        namespace: "tmdb".to_owned(),
                        value: entry.id.to_string(),
                    }],
                });
                if items.len() == limit as usize {
                    return Ok(items);
                }
            }
            if page >= data.total_pages {
                break;
            }
        }
        Ok(items)
    }
}

impl ScraperGuest for TmdbScraper {
    fn search(query: ScrapeQuery, limit: u32) -> Result<Vec<SearchHit>, ExtensionError> {
        let cfg = load_config_strict()?;
        let title = query.title.trim();
        if title.is_empty() {
            return Ok(Vec::new());
        }
        let chain = cfg.effective_chain(&query.languages);
        let lang = cfg.primary_api_lang(&chain);
        let max_items = (limit as usize).clamp(1, 25);
        let mut hits = Vec::new();

        match query.kind {
            MediaKind::Movie => {
                let mut q = vec![
                    ("query", title.to_owned()),
                    ("language", lang),
                    ("include_adult", cfg.include_adult.to_string()),
                ];
                if let Some(y) = query.year {
                    q.push(("year", y.to_string()));
                }
                let resp: SearchResp<SearchMovieItem> = tmdb_get(&cfg, "/search/movie", &q)?;
                for item in resp.results.into_iter().take(max_items) {
                    let cand_title = if item.title.trim().is_empty() {
                        item.original_title.clone()
                    } else {
                        item.title
                    };
                    let orig = non_empty_str(&item.original_title);
                    let release_year = item.release_date.as_deref().and_then(parse_year);
                    let score = score_title_year(
                        title,
                        query.year,
                        &cand_title,
                        orig.as_deref(),
                        release_year,
                    );
                    hits.push(SearchHit {
                        external_id: item.id.to_string(),
                        kind: MediaKind::Movie,
                        title: cand_title,
                        original_title: orig,
                        release_year,
                        poster_url: cfg.image_url("w342", item.poster_path.as_deref()),
                        score,
                    });
                }
            }
            MediaKind::Tv => {
                let mut q = vec![
                    ("query", title.to_owned()),
                    ("language", lang),
                    ("include_adult", cfg.include_adult.to_string()),
                ];
                if let Some(y) = query.year {
                    q.push(("first_air_date_year", y.to_string()));
                }
                let resp: SearchResp<SearchTvItem> = tmdb_get(&cfg, "/search/tv", &q)?;
                for item in resp.results.into_iter().take(max_items) {
                    let cand_title = if item.name.trim().is_empty() {
                        item.original_name.clone()
                    } else {
                        item.name
                    };
                    let orig = non_empty_str(&item.original_name);
                    let release_year = item.first_air_date.as_deref().and_then(parse_year);
                    let score = score_title_year(
                        title,
                        query.year,
                        &cand_title,
                        orig.as_deref(),
                        release_year,
                    );
                    hits.push(SearchHit {
                        external_id: item.id.to_string(),
                        kind: MediaKind::Tv,
                        title: cand_title,
                        original_title: orig,
                        release_year,
                        poster_url: cfg.image_url("w342", item.poster_path.as_deref()),
                        score,
                    });
                }
            }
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
        let cfg = load_config_strict()?;
        let tmdb_id = parse_tmdb_id(&external_id)
            .ok_or_else(|| err_invalid(format!("Invalid TMDB ID: {external_id}")))?;
        let chain = cfg.effective_chain(&languages);
        match kind {
            MediaKind::Movie => fetch_movie_detail(&cfg, tmdb_id, &chain),
            MediaKind::Tv => fetch_tv_detail(&cfg, tmdb_id, season, episode, &chain),
        }
    }

    fn get_season_episodes(
        external_id: String,
        season_number: i32,
        languages: Vec<String>,
    ) -> Result<ScrapedSeason, ExtensionError> {
        let cfg = load_config_strict()?;
        let tmdb_id = parse_tmdb_id(&external_id)
            .ok_or_else(|| err_invalid(format!("Invalid TMDB ID: {external_id}")))?;
        let chain = cfg.effective_chain(&languages);
        let lang = cfg.primary_api_lang(&chain);
        fetch_season_detail(&cfg, tmdb_id, season_number, &lang)
    }

    fn scrape(query: ScrapeQuery) -> Result<Option<ScrapedMedia>, ExtensionError> {
        let cfg: TmdbConfig = config_or_default();
        if cfg.api_key.trim().is_empty() {
            return Err(err(
                ErrorCode::AuthRequired,
                "TMDB API key or v4 read access token is not configured",
            ));
        }
        let chain = cfg.effective_chain(&query.languages);
        let primary_lang = cfg.primary_api_lang(&chain);

        if query
            .external_ids
            .iter()
            .any(|id| supported(query.kind, &id.namespace.to_ascii_lowercase()))
        {
            let Some((id, confirmed)) = resolve_inputs(&cfg, query.kind, &query.external_ids)?
            else {
                return Ok(None);
            };
            let mut media = match query.kind {
                MediaKind::Movie => fetch_movie_detail(&cfg, id, &chain)?,
                MediaKind::Tv => fetch_tv_detail(&cfg, id, query.season, query.episode, &chain)?,
            };
            for input in confirmed {
                merge_id(&mut media.external_ids, &input.namespace, &input.value)?;
            }
            return Ok(Some(media));
        }

        let title = query.title.trim();
        if title.is_empty() {
            return Ok(None);
        }
        match query.kind {
            MediaKind::Movie => {
                if let Some(id) = search_movie_id(&cfg, title, query.year, &primary_lang)? {
                    return fetch_movie_detail(&cfg, id, &chain).map(Some);
                }
            }
            MediaKind::Tv => {
                if let Some(id) = search_tv_id(&cfg, title, query.year, &primary_lang)? {
                    return fetch_tv_detail(&cfg, id, query.season, query.episode, &chain)
                        .map(Some);
                }
            }
        }
        Ok(None)
    }
}

export_extension!(TmdbScraper);

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn find_rejects_ambiguous_results_and_never_promotes_other_levels() {
        let response = || {
            serde_json::from_str(
                r#"{"movie_results":[{"id":1},{"id":2}],"tv_season_results":[{"id":3}]}"#,
            )
            .unwrap()
        };
        assert!(unique_match(response(), MediaKind::Movie).is_err());
        assert_eq!(unique_match(response(), MediaKind::Tv).unwrap(), None);
    }

    #[test]
    fn confirmed_input_survives_missing_detail_but_not_conflicts() {
        let ext: TmdbExternalIds = serde_json::from_str(r#"{"id":42,"tvdb_id":17}"#).unwrap();
        assert!(detail_ids(MediaKind::Tv, 43, 43, Some(&ext)).is_err());
        let mut ids = detail_ids(MediaKind::Movie, 42, 42, Some(&ext)).unwrap();
        merge_id(&mut ids, "imdb", "tt1234567").unwrap();
        assert_eq!(ids.len(), 2);
        assert!(merge_id(&mut ids, "imdb", "tt1234568").is_err());
    }
}
