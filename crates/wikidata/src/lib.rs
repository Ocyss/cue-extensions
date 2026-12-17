mod api;
mod identity;
mod media;

use cue_extension_sdk::{
    ExtensionGuest, IdentityGuest, IdentityQuery, PersonIdentityQuery, PersonScraperGuest,
    ScrapedPerson, export_extension, prelude::*,
};
use identity::{Domain, qid};
use serde_json::Value;
use std::collections::HashMap;

struct Wikidata;
impl ExtensionGuest for Wikidata {
    fn health() -> Result<String, ExtensionError> {
        match api::entities(&["Q5"], &["en".into()], "labels") {
            // A temporary cooldown does not invalidate this zero-config extension.
            Err(e) if e.code == ErrorCode::RateLimited => Ok(e.message),
            Err(e) => Err(e),
            Ok(items) if items.is_empty() => Err(err_not_found("Missing Wikidata human entity")),
            Ok(_) => Ok("ok".into()),
        }
    }
}

fn best_statements<'a>(e: &'a Value, property: &str) -> impl Iterator<Item = &'a Value> {
    let statements = e["claims"][property]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let rank = if statements.iter().any(|s| s["rank"] == "preferred") {
        "preferred"
    } else {
        "normal"
    };
    statements.iter().filter(move |s| s["rank"] == rank)
}
fn values<'a>(e: &'a Value, property: &str) -> impl Iterator<Item = &'a Value> {
    best_statements(e, property).filter_map(|s| s["mainsnak"]["datavalue"].get("value"))
}
fn refs<'a>(e: &'a Value, p: &str) -> impl Iterator<Item = &'a str> {
    values(e, p)
        .filter_map(|v| v["id"].as_str())
        .filter(|s| qid(s))
}
fn text(e: &Value, p: &str) -> Option<String> {
    values(e, p).find_map(|v| non_empty_str(v["text"].as_str()?))
}
fn languages(tags: &[String]) -> Vec<String> {
    let mut out = vec![];
    for tag in tags.iter().take(10) {
        let tag = tag.to_ascii_lowercase().replace('_', "-");
        if tag == "original"
            || tag.is_empty()
            || tag.len() > 35
            || !tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            continue;
        }
        let base = tag.split('-').next().unwrap();
        let script = match tag.as_str() {
            "zh-cn" | "zh-sg" => "zh-hans",
            "zh-tw" | "zh-hk" | "zh-mo" => "zh-hant",
            _ => base,
        };
        for code in [tag.as_str(), script, base] {
            if !out.iter().any(|s| s == code) {
                out.push(code.to_owned());
            }
        }
    }
    // Wikidata often stores international names only under the default `mul` label.
    for fallback in ["en", "mul"] {
        if !out.iter().any(|s| s == fallback) {
            out.push(fallback.into());
        }
    }
    out
}
fn localized(e: &Value, key: &str, langs: &[String]) -> Option<String> {
    langs
        .iter()
        .find_map(|lang| non_empty_str(e[key][lang]["value"].as_str()?))
}
fn labels(
    e: &Value,
    props: &[&str],
    langs: &[String],
) -> Result<HashMap<String, String>, ExtensionError> {
    let mut ids = vec![];
    for id in props.iter().flat_map(|p| refs(e, p)) {
        if !ids.contains(&id) {
            ids.push(id);
        }
        if ids.len() == 50 {
            break;
        }
    }
    Ok(api::entities(&ids, langs, "labels")?
        .iter()
        .filter_map(|item| {
            Some((
                item["id"].as_str()?.to_owned(),
                localized(item, "labels", langs)?,
            ))
        })
        .collect())
}
fn date(e: &Value, p: &str) -> (Option<i32>, Option<String>) {
    for v in values(e, p) {
        let Some(time) = v["time"].as_str().and_then(|t| t.strip_prefix('+')) else {
            continue;
        };
        let precision = v["precision"].as_u64().unwrap_or_default();
        if precision < 9 || time.get(4..5) != Some("-") {
            continue;
        }
        let year = time.get(..4).and_then(|y| y.parse().ok());
        let day = time.get(..10).filter(|s| {
            precision >= 11
                && !s.contains("-00")
                && !v["calendarmodel"]
                    .as_str()
                    .is_some_and(|m| !m.ends_with("/Q1985727"))
        });
        return (year, day.map(str::to_owned));
    }
    (None, None)
}
fn homepage(e: &Value) -> Option<String> {
    values(e, "P856")
        .filter_map(Value::as_str)
        .find(|url| {
            (url.starts_with("https://") || url.starts_with("http://"))
                && !url.chars().any(char::is_whitespace)
        })
        .map(str::to_owned)
}
fn image(e: &Value, p: &str) -> Option<String> {
    values(e, p).find_map(|v| {
        Some(format!(
            "https://commons.wikimedia.org/wiki/Special:FilePath/{}",
            url_encode(&non_empty_str(v.as_str()?)?.replace(' ', "_"))
        ))
    })
}

impl PersonScraperGuest for Wikidata {
    fn get_person_details(
        source: ExternalId,
        languages_requested: Vec<String>,
    ) -> Result<ScrapedPerson, ExtensionError> {
        let langs = languages(&languages_requested);
        let e = Domain::Person
            .lookup(&source, &langs)?
            .ok_or_else(|| err_not_found("No unique Wikidata person"))?;
        let names = labels(&e, &["P19", "P106"], &langs)?;
        person(&e, &langs, &names)
    }
}
fn person(
    e: &Value,
    langs: &[String],
    names: &HashMap<String, String>,
) -> Result<ScrapedPerson, ExtensionError> {
    let original_name = text(e, "P1559").or_else(|| text(e, "P1477"));
    let name = localized(e, "labels", langs)
        .or_else(|| original_name.clone())
        .ok_or_else(|| err_not_found("Missing Wikidata person name"))?;
    let localized_names = langs
        .iter()
        .filter_map(|lang| {
            Some((
                lang.clone(),
                non_empty_str(e["labels"][lang]["value"].as_str()?)?,
            ))
        })
        .collect();
    let mut aliases = vec![];
    for lang in langs {
        for item in std::iter::once(&e["labels"][lang])
            .chain(e["aliases"][lang].as_array().into_iter().flatten())
        {
            if let Some(alias) = item["value"].as_str().and_then(non_empty_str)
                && alias != name
                && !aliases.contains(&alias)
            {
                aliases.push(alias);
            }
        }
    }
    let gender = refs(e, "P21")
        .find_map(|id| match id {
            "Q6581097" => Some("male"),
            "Q6581072" => Some("female"),
            "Q48270" => Some("non_binary"),
            _ => None,
        })
        .map(str::to_owned);
    let (biography_language, biography) = langs
        .iter()
        .find_map(|lang| {
            let description = non_empty_str(e["descriptions"][lang]["value"].as_str()?)?;
            Some((lang.clone(), description))
        })
        .unzip();
    let mut external_links: Vec<(cue_extension_sdk::PersonLinkPlatform, String)> =
        identity::person_links(e).collect();
    let external_ids = Domain::Person.ids(e);
    if let Some(id) = external_ids
        .iter()
        .find(|id| id.namespace == "douban_personage")
    {
        external_links.push((
            cue_extension_sdk::PersonLinkPlatform::Douban,
            format!("https://www.douban.com/personage/{}/", id.value),
        ));
    }
    Ok(ScrapedPerson {
        external_ids,
        external_links,
        biography_language,
        name,
        original_name,
        localized_names,
        aliases,
        gender,
        biography,
        birthday: date(e, "P569").1,
        deathday: date(e, "P570").1,
        place_of_birth: refs(e, "P19").find_map(|id| names.get(id).cloned()),
        profile_url: image(e, "P18"),
        profile_fetch_auth: None,
        homepage: homepage(e),
        known_for_department: refs(e, "P106").find_map(|id| names.get(id).cloned()),
    })
}
export_extension!(Wikidata);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn person_links_are_not_identity_and_description_tracks_fallback() {
        let e = json!({"id":"Q42", "labels":{"en":{"value":"Example"}},
            "descriptions":{"en":{"value":"Actor"}},
            "sitelinks":{
                "enwiki":{"url":"https://en.wikipedia.org/wiki/Example"},
                "zhwiki":{"url":"https://zh.wikipedia.org/wiki/Example"},
                "commonswiki":{"url":"https://commons.wikimedia.org/wiki/Example"}},
            "claims":{
                "P2002":[{"rank":"normal","mainsnak":{"datavalue":{"value":"example"}}}],
                "P2003":[{"rank":"normal","mainsnak":{"datavalue":{"value":"../bad"}}}]}});
        let p = person(&e, &languages(&["zh-CN".into()]), &HashMap::new()).unwrap();
        assert_eq!(p.biography_language.as_deref(), Some("en"));
        assert_eq!(
            p.external_links,
            [
                (
                    "wikipedia:zh".into(),
                    "https://zh.wikipedia.org/wiki/Example".into()
                ),
                (
                    "wikipedia:en".into(),
                    "https://en.wikipedia.org/wiki/Example".into()
                ),
                ("twitter".into(), "https://x.com/example".into()),
            ]
        );
        assert!(!p.external_ids.iter().any(|id| id.namespace == "twitter"));
    }

    #[test]
    fn person_accounts_topics_and_artist_links_are_not_identity_keys() {
        let claim = |v: &str| json!({"rank":"normal","mainsnak":{"datavalue":{"value":v}}});
        let mut e = json!({"id":"Q42","labels":{"en":{"value":"Example"}},"claims":{
            "P5284":[claim("1041029")],"P12836":[claim("27246784")],
            "P6455":[claim("1234")],"P3579":[claim("u/5934019851")],"P7120":[claim("not_a_sec_uid")],
            "P3553":[claim("20030422")],"P8672":[claim("806225270591995904")],
            "P10410":[claim("000qrPik2w6lDr")],"P1902":[claim("06HL4z0CvFAxyc27GXpf02")],
            "P2397":[claim("UCqECaJ8Gagnn7YCbPEzWH6g")],"P2003":[claim("one"),claim("two")]
        }});
        let p = person(&e, &languages(&[]), &HashMap::new()).unwrap();
        assert_eq!(p.external_ids.len(), 3);
        assert_eq!(
            p.external_links,
            [
                (
                    "youtube".into(),
                    "https://www.youtube.com/channel/UCqECaJ8Gagnn7YCbPEzWH6g".into()
                ),
                ("bilibili".into(), "https://space.bilibili.com/1234".into()),
                ("weibo".into(), "https://weibo.com/u/5934019851".into()),
                (
                    "spotify".into(),
                    "https://open.spotify.com/artist/06HL4z0CvFAxyc27GXpf02".into()
                ),
                (
                    "qqmusic".into(),
                    "https://y.qq.com/n/ryqq/singer/000qrPik2w6lDr".into()
                ),
                (
                    "zhihu_topic".into(),
                    "https://www.zhihu.com/topic/20030422".into()
                ),
                (
                    "twitter_topic".into(),
                    "https://x.com/i/topics/806225270591995904".into()
                ),
                (
                    "douban_personage".into(),
                    "https://www.douban.com/personage/27246784/".into()
                )
            ]
        );
        e["claims"] = json!({"P3579":[claim("u/../bad")],"P2397":[claim("not_a_channel")],"P6455":[claim("abc")],"P10410":[claim("abc?x")],"P1902":[claim("123")]});
        assert_eq!(identity::person_links(&e).count(), 0);
    }

    #[test]
    fn localized_person_uses_best_rank_and_respects_precision() {
        let e = json!({"id":"Q42","labels":{"zh-hant":{"value":"Example TW"},"en":{"value":"Example"}},"aliases":{"en":[{"value":"Example"},{"value":"Other"}]},"claims":{
            "P569":[{"rank":"normal","mainsnak":{"datavalue":{"value":{"time":"+1990-01-01T00:00:00Z","precision":11}}}},{"rank":"preferred","mainsnak":{"datavalue":{"value":{"time":"+1991-00-00T00:00:00Z","precision":9}}}}],
            "P856":[{"rank":"deprecated","mainsnak":{"datavalue":{"value":"https://old.example"}}}],
            "P19":[{"rank":"normal","mainsnak":{"datavalue":{"value":{"id":"Q1"}}}}]
        }});
        let p = person(
            &e,
            &languages(&["zh-TW".into()]),
            &HashMap::from([("Q1".into(), "City".into())]),
        )
        .unwrap();
        assert_eq!(p.name, "Example TW");
        assert_eq!(p.aliases, ["Example", "Other"]);
        assert_eq!(
            p.localized_names[0],
            ("zh-hant".into(), "Example TW".into())
        );
        assert_eq!(p.place_of_birth.as_deref(), Some("City"));
        assert_eq!(date(&e, "P569"), (Some(1991), None));
        assert!(p.homepage.is_none());
    }
}
