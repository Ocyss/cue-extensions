use cue_extension_sdk::{
    PersonScraperGuest, ScrapedPerson,
    prelude::{
        ExtensionError, ExternalId, config_or_default, err_invalid, non_empty_str, normalize_date,
    },
};
use serde_json::Value;

use crate::{
    DoubanExtension,
    client::get_rexxar_json,
    protocol::{DESKTOP_HOST, MOBILE_HOST, person_gender},
};

impl PersonScraperGuest for DoubanExtension {
    fn get_person_details(
        source: ExternalId,
        _languages: Vec<String>,
    ) -> Result<ScrapedPerson, ExtensionError> {
        fetch(source)
    }
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit())
}

pub fn link_id(url: &str) -> Option<(&'static str, &str)> {
    let path = url.trim().split(['?', '#']).next()?.trim_end_matches('/');
    let app = path.strip_prefix("douban://douban.com/");
    let (ns, id) = if let Some(id) = path
        .strip_prefix("https://movie.douban.com/celebrity/")
        .or_else(|| path.strip_prefix("/celebrity/"))
        .or_else(|| app?.strip_prefix("celebrity/"))
    {
        ("douban", id)
    } else if let Some(id) = path
        .strip_prefix("https://www.douban.com/personage/")
        .or_else(|| path.strip_prefix("/personage/"))
        .or_else(|| app?.strip_prefix("personage/"))
    {
        ("douban_personage", id)
    } else {
        let id = app?.strip_prefix("subject/")?;
        if !url
            .split_once('?')?
            .1
            .split('&')
            .any(|v| v == "subtype=person")
        {
            return None;
        }
        ("douban_personage", id)
    };
    valid_id(id).then_some((ns, id))
}

pub fn image_url(value: &Value) -> Option<String> {
    [value, &value["large"], &value["normal"], &value["url"]]
        .into_iter()
        .find_map(|v| v.as_str().and_then(non_empty_str))
}

fn imdb_id(raw: &str) -> Result<&str, ExtensionError> {
    let raw = raw.trim();
    let id = raw
        .strip_prefix("https://www.imdb.com/name/")
        .or_else(|| raw.strip_prefix("https://imdb.com/name/"))
        .map(|v| {
            v.split(['?', '#'])
                .next()
                .unwrap_or_default()
                .trim_end_matches('/')
        })
        .unwrap_or(raw);
    if !id.strip_prefix("nm").is_some_and(|s| {
        s.len() >= 7 && s.bytes().all(|b| b.is_ascii_digit()) && !s.trim_matches('0').is_empty()
    }) {
        return Err(err_invalid("Invalid IMDb person ID"));
    }
    Ok(id)
}

fn numeric_id(value: &Value) -> Option<String> {
    let id = value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_u64().map(|n| n.to_string()))?;
    valid_id(&id).then_some(id)
}

// The celebrity endpoint takes P5284 but now returns a person subject (P12836).
// Only personage/{id}.celebrity_id proves the reverse mapping.
fn profiles(
    source: &ExternalId,
    need_profile: bool,
    mut get: impl FnMut(&str, &str) -> Result<Value, ExtensionError>,
) -> Result<(Value, Vec<ExternalId>), ExtensionError> {
    let invalid = || err_invalid("Mismatched Douban person identity");
    if !valid_id(&source.value) {
        return Err(invalid());
    }
    let mut profile = None;
    let personage = match source.namespace.as_str() {
        "douban" => {
            let raw = get("celebrity", &source.value)?;
            let id = numeric_id(&raw["id"]).ok_or_else(invalid)?;
            if raw["subtype"] != "person"
                && !["url", "uri"].iter().any(|key| {
                    raw[*key].as_str().and_then(link_id) == Some(("douban_personage", id.as_str()))
                })
            {
                return Err(invalid());
            }
            profile = Some(raw);
            id
        }
        "douban_personage" => source.value.clone(),
        _ => return Err(invalid()),
    };
    let summary = get("personage", &personage)?;
    let celebrity = numeric_id(&summary["celebrity_id"]);
    if numeric_id(&summary["id"]).as_ref() != Some(&personage)
        || (source.namespace == "douban" && celebrity.as_ref() != Some(&source.value))
    {
        return Err(invalid());
    }
    if need_profile
        && profile.is_none()
        && let Some(id) = &celebrity
    {
        profile = Some(get("celebrity", id)?);
    }
    for raw in std::iter::once(&summary).chain(profile.iter()) {
        if numeric_id(&raw["id"]).as_ref() != Some(&personage)
            || raw["subtype"].as_str().is_some_and(|t| t != "person")
            || numeric_id(&raw["celebrity_id"]).is_some_and(|id| Some(&id) != celebrity.as_ref())
        {
            return Err(invalid());
        }
        for url in [raw["url"].as_str(), raw["uri"].as_str()]
            .into_iter()
            .flatten()
        {
            match link_id(url) {
                Some(("douban_personage", id)) if id == personage => (),
                Some(("douban", id)) if celebrity.as_deref() == Some(id) => (),
                _ => return Err(invalid()),
            }
        }
    }
    let mut ids = vec![ExternalId {
        namespace: "douban_personage".into(),
        value: personage,
    }];
    if let Some(value) = celebrity {
        ids.push(ExternalId {
            namespace: "douban".into(),
            value,
        });
    }
    Ok((profile.unwrap_or(summary), ids))
}

fn info(raw: &Value) -> impl Iterator<Item = (&'static str, &str)> {
    raw["extra"]["info"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            Some((
                crate::protocol::person_field(row[0].as_str()?)?,
                row[1].as_str()?.trim(),
            ))
        })
}

fn lookup(
    source: &ExternalId,
    need_profile: bool,
    desktop_identity: bool,
) -> Result<(Value, Vec<ExternalId>), ExtensionError> {
    let cfg = config_or_default();
    let (raw, mut ids) = profiles(source, need_profile, |kind, id| {
        let referer = if kind == "celebrity" {
            format!("{MOBILE_HOST}/movie/celebrity/{id}/")
        } else {
            format!("https://www.douban.com/personage/{id}/")
        };
        get_rexxar_json(&cfg, &format!("{kind}/{id}"), &referer, &[])
    })?;
    if !need_profile {
        return Ok((raw, ids));
    }
    let mut imdb = None;
    for value in ["imdb_id", "imdb", "imdb_url"]
        .into_iter()
        .filter_map(|key| raw[key].as_str())
        .chain(info(&raw).filter_map(|(key, v)| (key == "imdb").then_some(v)))
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let value = imdb_id(value)?;
        if imdb.is_some_and(|prev| prev != value) {
            return Err(err_invalid("Conflicting IMDb person IDs"));
        }
        imdb = Some(value);
    }
    let mut imdb = imdb.map(str::to_owned);
    if desktop_identity && imdb.is_none() && cfg.enable_desktop_fallback {
        let page = crate::client::get_subject_html(&cfg, &person_url(source))?;
        let mut matched = false;
        for node in page.css("link[rel=canonical], meta[property='og:url']")? {
            let url = node
                .attr("href")?
                .or(node.attr("content")?)
                .unwrap_or_default();
            if !ids
                .iter()
                .any(|id| link_id(&url) == Some((id.namespace.as_str(), id.value.as_str())))
            {
                return Err(err_invalid("Mismatched Douban person page"));
            }
            matched = true;
        }
        if matched {
            for link in
                page.css("#headline a[href*='imdb.com/name/'], .info a[href*='imdb.com/name/']")?
            {
                let url = link.attr("href")?.unwrap_or_default();
                let value = imdb_id(&url)?;
                if imdb.as_deref().is_some_and(|prev| prev != value) {
                    return Err(err_invalid("Conflicting IMDb person IDs"));
                }
                imdb = Some(value.into());
            }
        }
    }
    if let Some(value) = imdb {
        ids.push(ExternalId {
            namespace: "imdb".into(),
            value,
        });
    }
    Ok((raw, ids))
}

fn person_url(id: &ExternalId) -> String {
    if id.namespace == "douban" {
        format!("{DESKTOP_HOST}/celebrity/{}/", id.value)
    } else {
        format!("https://www.douban.com/personage/{}/", id.value)
    }
}

pub fn resolve(
    query: cue_extension_sdk::PersonIdentityQuery,
) -> Result<Vec<ExternalId>, ExtensionError> {
    let other = match query.source.namespace.as_str() {
        "douban" => "douban_personage",
        "douban_personage" => "douban",
        _ => return Ok(vec![]),
    };
    let wants_imdb = query.targets.iter().any(|ns| ns == "imdb");
    if !wants_imdb && !query.targets.iter().any(|ns| ns == other) {
        return Ok(vec![]);
    }
    let (_, mut ids) = lookup(&query.source, wants_imdb, wants_imdb)?;
    ids.retain(|id| {
        id.namespace != query.source.namespace && query.targets.contains(&id.namespace)
    });
    Ok(ids)
}

fn fetch(source: ExternalId) -> Result<ScrapedPerson, ExtensionError> {
    let (raw, external_ids) = lookup(&source, true, false)?;
    let external_links = external_ids
        .iter()
        .filter(|id| id.namespace == "douban_personage")
        .map(|id| (cue_extension_sdk::PersonLinkPlatform::Douban, person_url(id)))
        .collect();
    let text = |key: &str| {
        raw[key].as_str().and_then(non_empty_str).or_else(|| {
            info(&raw).find_map(|(k, v)| (k == key).then(|| non_empty_str(v)).flatten())
        })
    };
    let name = text("name")
        .or_else(|| text("title"))
        .ok_or_else(|| err_invalid("Missing Douban person name"))?;
    let aliases = ["aka", "aka_en", "aliases"]
        .into_iter()
        .flat_map(|key| raw[key].as_array().into_iter().flatten())
        .filter_map(|v| v.as_str().and_then(non_empty_str))
        .chain(
            info(&raw)
                .filter(|(k, _)| *k == "aliases")
                .flat_map(|(_, v)| v.split(" / ").filter_map(non_empty_str)),
        )
        .collect();
    let original_name = text("original_name")
        .or_else(|| text("name_en"))
        .or_else(|| text("latin_title"))
        .filter(|n| n != &name);
    let biography = text("intro")
        .or_else(|| text("summary"))
        .or_else(|| text("biography"));
    let profile_url = image_url(&raw["pic"])
        .or_else(|| image_url(&raw["avatar"]))
        .or_else(|| image_url(&raw["avatars"]))
        .or_else(|| image_url(&raw["cover"]["large"]));
    let profile_fetch_auth = crate::scraper::douban_image_auth(profile_url.as_deref());
    Ok(ScrapedPerson {
        external_ids,
        external_links,
        biography_language: biography.as_ref().map(|_| "zh-CN".into()),
        localized_names: vec![("zh-CN".into(), name.clone())],
        name,
        original_name,
        aliases,
        biography,
        gender: text("gender").as_deref().and_then(person_gender),
        birthday: text("birthday").as_deref().and_then(normalize_date),
        deathday: text("deathday").as_deref().and_then(normalize_date),
        place_of_birth: text("place_of_birth").or_else(|| text("born_place")),
        profile_url,
        profile_fetch_auth,
        homepage: text("homepage"),
        known_for_department: text("profession")
            .or_else(|| raw["professions"][0].as_str().and_then(non_empty_str)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_follow_only_explicit_cross_namespace_evidence() {
        let old = ExternalId {
            namespace: "douban".into(),
            value: "1041029".into(),
        };
        let new = ExternalId {
            namespace: "douban_personage".into(),
            value: "27246784".into(),
        };
        let profile = serde_json::json!({"id":27246784,"subtype":"person","url":"https://www.douban.com/personage/27246784",
            "extra":{"info":[["IMDb", "nm0000138"]]}});
        let summary = serde_json::json!({"id":"27246784","celebrity_id":"1041029","uri":"douban://douban.com/subject/27246784?subtype=person"});
        for source in [&old, &new] {
            let (raw, ids) = profiles(source, true, |kind, id| match (kind, id) {
                ("celebrity", "1041029") => Ok(profile.clone()),
                ("personage", "27246784") => Ok(summary.clone()),
                _ => panic!("crossed namespaces: {kind}/{id}"),
            })
            .unwrap();
            assert_eq!(info(&raw).next(), Some(("imdb", "nm0000138")));
            assert_eq!(ids.len(), 2);
            for expected in [&old, &new] {
                assert!(
                    ids.iter()
                        .any(|v| v.namespace == expected.namespace && v.value == expected.value)
                );
            }
        }
        assert!(
            profiles(&old, true, |kind, _| Ok(if kind == "celebrity" {
                profile.clone()
            } else {
                serde_json::json!({"id":27246784,"celebrity_id":"999"})
            }))
            .is_err()
        );
        assert!(
            profiles(&old, true, |kind, _| {
                assert_eq!(kind, "celebrity");
                Ok(serde_json::json!({"id":"1041029"}))
            })
            .is_err()
        );
        let (_, ids) = profiles(&new, true, |kind, _| {
            assert_eq!(kind, "personage");
            Ok(serde_json::json!({"id":27246784,"celebrity_id":""}))
        })
        .unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[0].namespace, "douban_personage");
    }

    #[test]
    fn person_links_reject_media_ids_and_foreign_origins() {
        assert_eq!(
            link_id("https://movie.douban.com/celebrity/123/"),
            Some(("douban", "123"))
        );
        assert_eq!(
            link_id("https://www.douban.com/personage/123/?x=1"),
            Some(("douban_personage", "123"))
        );
        assert_eq!(
            link_id("/personage/123/"),
            Some(("douban_personage", "123"))
        );
        assert_eq!(link_id("https://movie.douban.com/personage/123/"), None);
        assert_eq!(
            link_id("douban://douban.com/subject/123?subtype=movie"),
            None
        );
        assert_eq!(link_id("/subject/123/"), None);
        assert_eq!(link_id("https://example.org/celebrity/123/"), None);
        assert_eq!(
            imdb_id("https://www.imdb.com/name/nm0000138/?ref_=x").unwrap(),
            "nm0000138"
        );
        assert!(imdb_id("tt1234567").is_err());
        assert!(imdb_id("https://example.org/name/nm0000138/").is_err());
    }
}
