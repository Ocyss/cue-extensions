mod catalog;

use cue_extension_sdk::{
    ExtensionGuest, ScrapeQuery, ScrapedEpisode, ScrapedMedia, ScrapedRating, ScrapedSeason,
    ScraperGuest, SearchHit, export_extension,
    prelude::{
        ExtensionError, ExternalId, MediaKind, config_or_default, err_invalid, err_not_found, host,
        language_chain, log_info,
    },
};
use serde::Deserialize;

use catalog::{CATALOG, CatalogEntry};

#[derive(Debug, Deserialize)]
struct ScraperConfig {
    /// `"zh-CN"` (default) or `"en-US"`.
    #[serde(default = "default_lang")]
    preferred_language: String,
    #[serde(default = "default_min_score")]
    min_score: f32,
    #[serde(default = "default_true")]
    enable_procedural_fallback: bool,
    #[serde(default = "default_custom_rules")]
    custom_rules: Vec<CustomRule>,
}

#[derive(Debug, Deserialize)]
struct CustomRule {
    /// Substring (case-insensitive) matched against title or raw_path.
    contains: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    year: Option<i32>,
    #[serde(default)]
    genres: Vec<String>,
    #[serde(default)]
    content_rating: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    countries: Vec<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    plot: Option<String>,
}

fn default_lang() -> String {
    "zh-CN".to_owned()
}

fn default_min_score() -> f32 {
    0.55
}

fn default_true() -> bool {
    true
}

fn default_custom_rules() -> Vec<CustomRule> {
    vec![
        CustomRule {
            contains: "流浪地球2".to_owned(),
            title: Some("流浪地球2".to_owned()),
            kind: Some("movie".to_owned()),
            year: Some(2023),
            genres: vec!["sci_fi".to_owned(), "adventure".to_owned()],
            content_rating: None,
            tags: Vec::new(),
            countries: vec!["CN".to_owned()],
            language: Some("zh".to_owned()),
            plot: Some(
                "太阳即将毁灭，人类在地球表面建造出巨大的推进器，寻找新的家园。".to_owned(),
            ),
        },
        CustomRule {
            contains: "庆余年".to_owned(),
            title: Some("庆余年".to_owned()),
            kind: Some("tv".to_owned()),
            year: Some(2019),
            genres: vec!["drama".to_owned(), "fantasy".to_owned(), "action".to_owned()],
            content_rating: None,
            tags: Vec::new(),
            countries: vec!["CN".to_owned()],
            language: Some("zh".to_owned()),
            plot: Some(
                "身世神秘的少年范闲历经家族、江湖与庙堂的种种考验，探寻身世之谜。".to_owned(),
            ),
        },
    ]
}

impl Default for ScraperConfig {
    fn default() -> Self {
        Self {
            preferred_language: default_lang(),
            min_score: default_min_score(),
            enable_procedural_fallback: true,
            custom_rules: default_custom_rules(),
        }
    }
}

fn load_and_validate_config() -> Result<ScraperConfig, ExtensionError> {
    let raw = host::get_config();
    let cfg: ScraperConfig = if raw.trim().is_empty() {
        ScraperConfig::default()
    } else {
        serde_json::from_str(&raw)
            .map_err(|e| err_invalid(format!("Invalid config JSON: {e}")))?
    };
    if !(0.0..=1.0).contains(&cfg.min_score) {
        return Err(err_invalid("min_score must be between 0.0 and 1.0"));
    }
    for (idx, rule) in cfg.custom_rules.iter().enumerate() {
        if rule.contains.trim().is_empty() {
            return Err(err_invalid(format!(
                "Custom rule #{} is missing required 'contains' keyword",
                idx + 1
            )));
        }
    }
    Ok(cfg)
}

struct LocalScraper;

impl ExtensionGuest for LocalScraper {
    fn health() -> Result<String, ExtensionError> {
        let cfg = load_and_validate_config()?;
        Ok(format!(
            "ok (custom_rules={}, catalog={})",
            cfg.custom_rules.len(),
            CATALOG.len()
        ))
    }
}

impl ScraperGuest for LocalScraper {
    fn search(query: ScrapeQuery, limit: u32) -> Result<Vec<SearchHit>, ExtensionError> {
        let cfg: ScraperConfig = config_or_default();
        let prefer_en = prefer_english(&query.languages, &cfg);
        let max_hits = (limit as usize).clamp(1, 50);

        let mut hits: Vec<SearchHit> = Vec::new();
        if let Some(custom) = match_custom_rules(&query, &cfg.custom_rules) {
            hits.push(SearchHit {
                external_id: custom.primary_external_id,
                kind: custom.kind,
                title: custom.title,
                original_title: custom.original_title,
                release_year: custom.release_year,
                poster_url: custom.poster_url,
                score: 1.0,
            });
        }

        let scored = rank_catalog(&query);
        for (entry, score) in scored {
            if hits.len() >= max_hits {
                break;
            }
            hits.push(SearchHit {
                external_id: entry.id.to_owned(),
                kind: entry.kind,
                title: if prefer_en {
                    entry.title_en
                } else {
                    entry.title_zh
                }
                .to_owned(),
                original_title: Some(entry.original_title.to_owned()),
                release_year: Some(entry.year),
                poster_url: None,
                score,
            });
        }
        hits.truncate(max_hits);
        Ok(hits)
    }

    fn get_details(
        external_id: String,
        _kind: MediaKind,
        season: Option<i32>,
        episode: Option<i32>,
        languages: Vec<String>,
    ) -> Result<ScrapedMedia, ExtensionError> {
        let cfg: ScraperConfig = config_or_default();
        let prefer_en = prefer_english(&languages, &cfg);
        let entry = CATALOG
            .iter()
            .find(|e| {
                e.id == external_id
                    || e.tmdb_id == external_id
                    || e.imdb_id.eq_ignore_ascii_case(&external_id)
                    || e.douban_id == external_id
            })
            .ok_or_else(|| err_not_found(format!("unknown external_id: {external_id}")))?;
        Ok(entry.to_scraped_media(prefer_en, season, episode))
    }

    fn get_season_episodes(
        external_id: String,
        season_number: i32,
        languages: Vec<String>,
    ) -> Result<ScrapedSeason, ExtensionError> {
        let cfg: ScraperConfig = config_or_default();
        let prefer_en = prefer_english(&languages, &cfg);
        let entry = CATALOG
            .iter()
            .find(|e| {
                e.id == external_id
                    || e.tmdb_id == external_id
                    || e.imdb_id.eq_ignore_ascii_case(&external_id)
                    || e.douban_id == external_id
            })
            .ok_or_else(|| err_not_found(format!("unknown external_id: {external_id}")))?;
        entry
            .build_season_guide(season_number, prefer_en)
            .ok_or_else(|| err_not_found(format!("season {season_number} not found for {external_id}")))
    }

    fn scrape(query: ScrapeQuery) -> Result<Option<ScrapedMedia>, ExtensionError> {
        let cfg: ScraperConfig = config_or_default();
        let prefer_en = prefer_english(&query.languages, &cfg);

        // Rule 1: Exact external ID match (including IDs embedded in raw_path).
        if let Some(entry) = match_by_external_ids(&query) {
            log_info(format!(
                "matched by external_id: {} -> {}",
                query.title, entry.id
            ));
            return Ok(Some(entry.to_scraped_media(
                prefer_en,
                query.season,
                query.episode,
            )));
        }

        // Rule 2: User-defined custom substring rules from config (takes precedence over catalog).
        if let Some(media) = match_custom_rules(&query, &cfg.custom_rules) {
            log_info(format!("matched custom rule: {}", media.title));
            return Ok(Some(media));
        }

        // Rule 3: Normalized alias & weighted fuzzy catalog match.
        let ranked = rank_catalog(&query);
        if let Some((best, score)) = ranked.first()
            && *score >= cfg.min_score
        {
            log_info(format!(
                "matched catalog ({score:.2}): {:?} -> {}",
                query.title, best.id
            ));
            return Ok(Some(best.to_scraped_media(
                prefer_en,
                query.season,
                query.episode,
            )));
        }

        // Rule 4: Procedural fallback for rapid organizer rule testing.
        if cfg.enable_procedural_fallback {
            let media = synthesize_procedural(&query);
            log_info(format!(
                "procedural fallback synthesized: {} (genres={:?}, countries={:?})",
                media.title, media.genres, media.countries
            ));
            return Ok(Some(media));
        }

        Ok(None)
    }
}

fn prefer_english(languages: &[String], cfg: &ScraperConfig) -> bool {
    let chain = language_chain(languages, &cfg.preferred_language);
    for lang in chain {
        let lower = lang.to_ascii_lowercase();
        if lower.starts_with("en") {
            return true;
        }
        if lower.starts_with("zh") {
            return false;
        }
    }
    false
}

fn match_by_external_ids(query: &ScrapeQuery) -> Option<&'static CatalogEntry> {
    for id in &query.external_ids {
        let ns = id.namespace.to_ascii_lowercase();
        let val = id.value.trim();
        if let Some(found) = CATALOG.iter().find(|e| match ns.as_str() {
            "local_mock" => e.id == val,
            "tmdb" => e.tmdb_id == val,
            "imdb" => e.imdb_id.eq_ignore_ascii_case(val),
            "douban" => e.douban_id == val,
            _ => false,
        }) {
            return Some(found);
        }
    }

    // Also inspect raw_path for `{douban-12345}` style tags.
    if let Some(raw) = query.raw_path.as_deref()
        && let Some(douban) = extract_tag_digits(raw, "douban")
        && let Some(found) = CATALOG.iter().find(|e| e.douban_id == douban)
    {
        return Some(found);
    }
    None
}

fn extract_tag_digits(haystack: &str, key: &str) -> Option<String> {
    let lower = haystack.to_ascii_lowercase();
    let idx = lower.find(key)?;
    let rest = &haystack[idx + key.len()..];
    let rest = rest.trim_start_matches(['-', '=', ':', '_', ' ']);
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 5 {
        Some(digits)
    } else {
        None
    }
}

fn normalize_key(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

fn rank_catalog(query: &ScrapeQuery) -> Vec<(&'static CatalogEntry, f32)> {
    let norm_title = normalize_key(&query.title);
    let norm_raw = query
        .raw_path
        .as_deref()
        .map(normalize_key)
        .unwrap_or_default();

    let mut out: Vec<(&'static CatalogEntry, f32)> = Vec::new();
    for entry in CATALOG {
        let mut title_score: f32 = 0.0;
        for alias in entry.aliases {
            let norm_alias = normalize_key(alias);
            if norm_alias.is_empty() {
                continue;
            }
            if !norm_title.is_empty() && norm_title == norm_alias {
                title_score = title_score.max(0.85);
            } else if !norm_title.is_empty()
                && (norm_title.contains(&norm_alias) || norm_alias.contains(&norm_title))
                && norm_title.chars().count() >= 2
                && norm_alias.chars().count() >= 2
            {
                let ratio = (norm_title.chars().count().min(norm_alias.chars().count()) as f32)
                    / (norm_title.chars().count().max(norm_alias.chars().count()) as f32);
                title_score = title_score.max(0.55 + 0.25 * ratio);
            } else if !norm_raw.is_empty()
                && norm_alias.chars().count() >= 3
                && norm_raw.contains(&norm_alias)
            {
                title_score = title_score.max(0.68);
            }
        }

        if title_score == 0.0 {
            continue;
        }

        let mut score = title_score;
        if entry.kind == query.kind {
            score += 0.08;
        } else {
            score -= 0.12;
        }

        if let Some(y) = query.year {
            let diff = (entry.year - y).abs();
            if diff == 0 {
                score += 0.12;
            } else if diff == 1 {
                score += 0.05;
            } else {
                score -= 0.15;
            }
        }

        out.push((entry, score.clamp(0.0, 1.0)));
    }

    out.sort_by(|a, b| b.1.total_cmp(&a.1));
    out
}

fn match_custom_rules(query: &ScrapeQuery, rules: &[CustomRule]) -> Option<ScrapedMedia> {
    let haystack = format!(
        "{} {}",
        query.title,
        query.raw_path.as_deref().unwrap_or_default()
    )
    .to_lowercase();

    for rule in rules {
        let needle = rule.contains.trim().to_lowercase();
        if needle.is_empty() || !haystack.contains(&needle) {
            continue;
        }
        let kind = match rule.kind.as_deref() {
            Some("tv") => MediaKind::Tv,
            Some("movie") => MediaKind::Movie,
            _ => query.kind,
        };
        let title = rule
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| query.title.clone());
        let id = format!("custom-{}", normalize_key(&title));
        return Some(build_synthetic_media(
            id,
            kind,
            title,
            rule.year.or(query.year),
            rule.content_rating.clone(),
            rule.genres.clone(),
            rule.tags.clone(),
            rule.countries.clone(),
            rule.language.clone(),
            rule.plot.clone(),
            query.season,
            query.episode,
        ));
    }
    None
}

fn synthesize_procedural(query: &ScrapeQuery) -> ScrapedMedia {
    let combined = format!(
        "{} {}",
        query.title,
        query.raw_path.as_deref().unwrap_or_default()
    );
    let lower = combined.to_ascii_lowercase();

    let mut genres: Vec<String> = Vec::new();
    let mut tags: Vec<String> = Vec::new();
    let mut content_rating: Option<String> = None;
    let mut countries: Vec<String> = Vec::new();
    let mut language = Some("en".to_owned());

    if lower.contains("18+")
        || lower.contains("r18")
        || lower.contains("nsfw")
        || combined.contains("成人")
        || combined.contains("限制级")
    {
        tags.push("18+".to_owned());
        content_rating = Some("R18".to_owned());
    }

    if lower.contains("anime")
        || combined.contains("动画")
        || combined.contains("动漫")
        || combined.contains("番剧")
    {
        genres.push("animation".to_owned());
        countries.push("JP".to_owned());
        language = Some("ja".to_owned());
    }
    if lower.contains("doc") || combined.contains("纪录") {
        genres.push("documentary".to_owned());
    }
    if lower.contains("sci") || combined.contains("科幻") {
        genres.push("sci_fi".to_owned());
    }
    if lower.contains("action") || combined.contains("动作") {
        genres.push("action".to_owned());
    }
    if combined.contains("华语")
        || combined.contains("国语")
        || combined.contains("国产")
        || lower.contains("cn_")
    {
        if !countries.iter().any(|c| c == "CN") {
            countries.push("CN".to_owned());
        }
        language = Some("zh".to_owned());
    }
    if combined.contains("韩剧") || lower.contains("kr_") {
        if !countries.iter().any(|c| c == "KR") {
            countries.push("KR".to_owned());
        }
        language = Some("ko".to_owned());
    }

    if genres.is_empty() {
        genres.push("drama".to_owned());
    }
    if countries.is_empty() {
        countries.push("US".to_owned());
    }

    let id = format!("proc-{}", normalize_key(&query.title));
    build_synthetic_media(
        id,
        query.kind,
        query.title.clone(),
        query.year,
        content_rating,
        genres,
        tags,
        countries,
        language,
        None,
        query.season,
        query.episode,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_synthetic_media(
    id: String,
    kind: MediaKind,
    title: String,
    year: Option<i32>,
    content_rating: Option<String>,
    genres: Vec<String>,
    tags: Vec<String>,
    countries: Vec<String>,
    language: Option<String>,
    plot: Option<String>,
    season: Option<i32>,
    episode: Option<i32>,
) -> ScrapedMedia {
    let (scraped_season, scraped_episode) = if kind == MediaKind::Tv {
        let sn = season.unwrap_or(1);
        let e = episode.map(|en| ScrapedEpisode {
            season_number: sn,
            episode_number: en,
            absolute_number: None,
            title: format!("Episode {en}"),
            plot: None,
            premiered: None,
            runtime_seconds: Some(2700),
            rating: None,
            still_url: None,
            custom_fields: Vec::new(),
        });
        let s = Some(ScrapedSeason {
            season_number: sn,
            title: format!("Season {sn}"),
            plot: None,
            premiered: None,
            expected_episode_count: None,
            poster_url: None,
            episodes: e.clone().into_iter().collect(),
            custom_fields: Vec::new(),
        });
        (s, e)
    } else {
        (None, None)
    };

    ScrapedMedia {
        kind,
        primary_external_id: id.clone(),
        title,
        original_title: None,
        plot: plot
            .filter(|s| !s.trim().is_empty())
            .or_else(|| Some("Synthetic test metadata generated by local-scraper.".to_owned())),
        outline: None,
        tagline: None,
        release_year: year,
        premiered: year.map(|y| format!("{y}-01-01")),
        runtime_seconds: Some(if kind == MediaKind::Tv { 2700 } else { 7200 }),
        content_rating: content_rating.filter(|s| !s.trim().is_empty()),
        genres,
        tags,
        countries,
        original_language: language,
        studios: vec!["Cue Test Studio".to_owned()],
        ratings: vec![ScrapedRating {
            provider: "local_mock".to_owned(),
            value: 8.0,
            max_value: Some(10.0),
            vote_count: Some(100),
        }],
        external_ids: vec![ExternalId {
            namespace: "local_mock".to_owned(),
            value: id,
        }],
        credits: Vec::new(),
        poster_url: None,
        backdrop_url: None,
        logo_url: None,
        artworks: Vec::new(),
        status: None,
        total_seasons: None,
        total_episodes: None,
        last_aired_date: None,
        next_air_date: None,
        air_schedule: None,
        seasons: scraped_season.clone().into_iter().collect(),
        season: scraped_season,
        episode: scraped_episode,
        custom_fields: Vec::new(),
    }
}

export_extension!(LocalScraper);
