use super::*;
use cue_extension_sdk::{
    ArtworkKind, CreditRole, CustomField, CustomFieldKind, ScrapeQuery, ScrapedArtwork,
    ScrapedCredit, ScrapedMedia, ScrapedSeason, ScraperGuest, SearchHit,
};

fn hit(e: &Value, kind: MediaKind, langs: &[String]) -> Option<SearchHit> {
    let original_title = text(e, "P1476");
    let title = localized(e, "labels", langs).or_else(|| original_title.clone())?;
    Some(SearchHit {
        external_id: e["id"].as_str()?.to_owned(),
        kind,
        title,
        original_title,
        release_year: date(e, "P577").0,
        poster_url: image(e, "P3383").or_else(|| image(e, "P18")),
        score: 1.0,
    })
}
fn search(
    query: &ScrapeQuery,
    limit: usize,
    langs: &[String],
) -> Result<Vec<(SearchHit, Value)>, ExtensionError> {
    let title = query.title.trim();
    if limit == 0 || title.is_empty() {
        return Ok(vec![]);
    }
    let ids = api::search(title, &langs[0], limit.clamp(10, 20))?;
    let entities = api::entities(
        &ids.iter().map(String::as_str).collect::<Vec<_>>(),
        langs,
        "claims|labels|descriptions",
    )?;
    let mut hits = vec![];
    for e in entities {
        if !Domain::from(query.kind).accepts(&e) {
            continue;
        }
        if let Some(mut h) = hit(&e, query.kind, langs) {
            h.score = score_title_year(
                title,
                query.year,
                &h.title,
                h.original_title.as_deref(),
                h.release_year,
            );
            hits.push((h, e));
        }
    }
    hits.sort_by(|a, b| b.0.score.total_cmp(&a.0.score));
    hits.truncate(limit);
    Ok(hits)
}

fn details(e: &Value, kind: MediaKind, langs: &[String]) -> Result<ScrapedMedia, ExtensionError> {
    let h = hit(e, kind, langs).ok_or_else(|| err_not_found("Missing Wikidata title"))?;
    let names = labels(
        e,
        &["P136", "P495", "P272", "P57", "P58", "P86", "P161"],
        langs,
    )?;
    let list = |p: &str| refs(e, p).filter_map(|id| names.get(id).cloned()).collect();
    let mut credits = vec![];
    for (p, role) in [
        ("P57", CreditRole::Director),
        ("P58", CreditRole::Writer),
        ("P86", CreditRole::Composer),
        ("P161", CreditRole::Actor),
    ] {
        for id in refs(e, p) {
            if let Some(name) = names.get(id) {
                credits.push(ScrapedCredit {
                    name: name.clone(),
                    role,
                    character: None,
                    external_ids: vec![ExternalId {
                        namespace: "wikidata".into(),
                        value: id.into(),
                    }],
                    original_name: None,
                    profile_url: None,
                    profile_fetch_auth: None,
                });
            }
        }
    }
    let mut custom_fields = vec![];
    if let Some(value) = homepage(e) {
        custom_fields.push(CustomField {
            key: "homepage".into(),
            label: None,
            value,
            kind: Some(CustomFieldKind::Url),
        });
    }
    let logo_url = image(e, "P154");
    let artworks = [
        (ArtworkKind::Poster, &h.poster_url),
        (ArtworkKind::Logo, &logo_url),
    ]
    .into_iter()
    .filter_map(|(kind, url)| {
        Some(ScrapedArtwork {
            kind,
            url: url.clone()?,
            width: None,
            height: None,
            language: None,
            score: None,
            fetch_auth: None,
        })
    })
    .collect();
    let count = |p: &str| values(e, p).find_map(|v| v["amount"].as_str()?.parse::<u32>().ok());
    Ok(ScrapedMedia {
        kind,
        primary_external_id: h.external_id,
        title: h.title,
        original_title: h.original_title,
        plot: None,
        outline: localized(e, "descriptions", langs),
        tagline: None,
        release_year: h.release_year,
        premiered: date(e, "P577").1,
        runtime_seconds: None,
        content_rating: None,
        genres: list("P136"),
        tags: vec![],
        countries: list("P495"),
        original_language: None,
        studios: list("P272"),
        ratings: vec![],
        external_ids: Domain::from(kind).ids(e),
        credits,
        poster_url: h.poster_url,
        backdrop_url: None,
        logo_url,
        artworks,
        status: None,
        total_seasons: count("P2437"),
        total_episodes: count("P1113"),
        last_aired_date: None,
        next_air_date: None,
        air_schedule: None,
        seasons: vec![],
        season: None,
        episode: None,
        custom_fields,
    })
}

#[test]
fn series_details_keep_only_work_ids_even_with_valid_social_accounts() {
    use serde_json::json;
    let statement = |v: Value| json!({"rank":"normal","mainsnak":{"datavalue":{"value":v}}});
    let item = json!({"id":"Q16538","labels":{"mul":{"value":"South Park"}},"claims":{
        "P31":[statement(json!({"id":"Q117467246"}))],
        "P4983":[statement(json!("2190"))],"P4947":[statement(json!("1"))],
        "P4835":[statement(json!("75897"))],"P7920":[statement(json!("2"))],
        "P2002":[statement(json!("SouthPark"))],"P2003":[statement(json!("southpark"))],
        "P2013":[statement(json!("SouthPark"))],"P7085":[statement(json!("southpark"))],
        "P2397":[statement(json!("UCqECaJ8Gagnn7YCbPEzWH6g"))]
    }});
    assert!(Domain::Tv.accepts(&item));
    assert!(!Domain::Movie.accepts(&item));
    let media = details(&item, MediaKind::Tv, &languages(&[])).unwrap();
    assert_eq!(media.title, "South Park");
    assert_eq!(
        media
            .external_ids
            .iter()
            .map(|id| (id.namespace.as_str(), id.value.as_str()))
            .collect::<Vec<_>>(),
        [("wikidata", "Q16538"), ("tmdb", "2190"), ("tvdb", "75897")]
    );
}

impl ScraperGuest for Wikidata {
    fn search(query: ScrapeQuery, limit: u32) -> Result<Vec<SearchHit>, ExtensionError> {
        Ok(
            search(&query, limit as usize, &languages(&query.languages))?
                .into_iter()
                .map(|(h, _)| h)
                .collect(),
        )
    }
    fn get_details(
        external_id: String,
        kind: MediaKind,
        _season: Option<i32>,
        _episode: Option<i32>,
        requested: Vec<String>,
    ) -> Result<ScrapedMedia, ExtensionError> {
        let langs = languages(&requested);
        let source = ExternalId {
            namespace: "wikidata".into(),
            value: external_id,
        };
        let item = Domain::from(kind)
            .lookup(&source, &langs)?
            .ok_or_else(|| err_not_found("No matching Wikidata work"))?;
        details(&item, kind, &langs)
    }
    fn get_season_episodes(
        _: String,
        _: i32,
        _: Vec<String>,
    ) -> Result<ScrapedSeason, ExtensionError> {
        Err(err(
            ErrorCode::Unsupported,
            "Wikidata does not supply an episode guide",
        ))
    }
    fn scrape(query: ScrapeQuery) -> Result<Option<ScrapedMedia>, ExtensionError> {
        let langs = languages(&query.languages);
        let domain = Domain::from(query.kind);
        if !query.external_ids.is_empty() {
            let direct = query
                .external_ids
                .iter()
                .find(|id| id.namespace.eq_ignore_ascii_case("wikidata"));
            for source in direct
                .into_iter()
                .chain(query.external_ids.iter().filter(|_| direct.is_none()))
            {
                if let Some(item) = domain.lookup(source, &langs)? {
                    let ids = domain.ids(&item);
                    if query.external_ids.iter().any(|given| {
                        ids.iter().any(|id| {
                            given.namespace.eq_ignore_ascii_case(&id.namespace)
                                && given.value.trim() != id.value
                        })
                    }) {
                        return Ok(None);
                    }
                    return details(&item, query.kind, &langs).map(Some);
                }
            }
            return Ok(None);
        }
        let title = query.title.trim().to_lowercase();
        let mut exact = search(&query, 20, &langs)?.into_iter().filter(|(h, _)| {
            (h.title.to_lowercase() == title
                || h.original_title
                    .as_ref()
                    .is_some_and(|t| t.to_lowercase() == title))
                && query.year.is_none_or(|y| Some(y) == h.release_year)
        });
        let Some((_, e)) = exact.next() else {
            return Ok(None);
        };
        if exact.next().is_some() {
            return Ok(None);
        }
        details(&e, query.kind, &langs).map(Some)
    }
}
