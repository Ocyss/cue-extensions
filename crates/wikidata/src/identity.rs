use super::*;

#[derive(Clone, Copy, PartialEq)]
pub enum Domain {
    Movie,
    Tv,
    Person,
}
impl From<MediaKind> for Domain {
    fn from(kind: MediaKind) -> Self {
        match kind {
            MediaKind::Movie => Self::Movie,
            MediaKind::Tv => Self::Tv,
        }
    }
}

// Movie, series, human. In particular, staff/people IDs are not character IDs.
const PROPERTIES: [(&str, [&str; 3]); 8] = [
    ("imdb", ["P345", "P345", "P345"]),
    ("tmdb", ["P4947", "P4983", "P4985"]),
    ("tvdb", ["P12196", "P4835", "P7920"]),
    ("douban", ["P4529", "P4529", "P5284"]),
    ("bangumi", ["P5732", "P5732", "P6298"]),
    ("anilist", ["P8729", "P8729", "P11227"]),
    ("mal", ["P4086", "P4086", "P4084"]),
    ("anidb", ["P5646", "P5646", "P5649"]),
];

fn number(s: &str) -> bool {
    !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit()) && !s.starts_with('0')
}
pub fn qid(s: &str) -> bool {
    s.strip_prefix('Q').is_some_and(number)
}

fn unique<'a>(e: &'a Value, property: &str) -> Option<&'a str> {
    let mut claims = values(e, property);
    let first = claims.next()?.as_str()?;
    claims.all(|v| v.as_str() == Some(first)).then_some(first)
}

use cue_extension_sdk::PersonLinkPlatform;

fn social_accounts(
    e: &Value,
) -> impl Iterator<Item = (PersonLinkPlatform, &'static str, &str)> {
    [
        (PersonLinkPlatform::X, "P2002", "https://x.com/"),
        (
            PersonLinkPlatform::Instagram,
            "P2003",
            "https://www.instagram.com/",
        ),
        (
            PersonLinkPlatform::Facebook,
            "P2013",
            "https://www.facebook.com/",
        ),
        (
            PersonLinkPlatform::Youtube,
            "P2397",
            "https://www.youtube.com/channel/",
        ),
        (
            PersonLinkPlatform::Douyin,
            "P7085",
            "https://www.tiktok.com/@",
        ),
    ]
    .into_iter()
    .filter_map(move |(platform, p, base)| {
        let handle = unique(e, p)?;
        if matches!(platform, PersonLinkPlatform::Youtube)
            && !(handle.len() == 24
                && handle.starts_with("UC")
                && handle.ends_with(['A', 'Q', 'g', 'w'])
                && !handle.contains('.'))
        {
            return None;
        }
        (handle.len() <= 128
            && handle.bytes().any(|b| b.is_ascii_alphanumeric())
            && handle
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')))
        .then_some((platform, base, handle))
    })
}

pub fn person_links(e: &Value) -> impl Iterator<Item = (PersonLinkPlatform, String)> + '_ {
    let accounts =
        social_accounts(e).map(|(platform, base, handle)| (platform, format!("{base}{handle}")));
    // P7120 is a Douyin username, not the sec_uid required by /user/.
    // P3553 and P8672 identify topics, not profile handles.
    let additional = [
        (
            PersonLinkPlatform::Bilibili,
            "P6455",
            "https://space.bilibili.com/",
        ),
        (PersonLinkPlatform::Weibo, "P3579", "https://weibo.com/"),
        (
            PersonLinkPlatform::Spotify,
            "P1902",
            "https://open.spotify.com/artist/",
        ),
        (
            PersonLinkPlatform::Qqmusic,
            "P10410",
            "https://y.qq.com/n/ryqq/singer/",
        ),
        (
            PersonLinkPlatform::Zhihu,
            "P3553",
            "https://www.zhihu.com/topic/",
        ),
        (
            PersonLinkPlatform::X,
            "P8672",
            "https://x.com/i/topics/",
        ),
    ]
    .into_iter()
    .filter_map(move |(platform, property, base)| {
        let id = unique(e, property)?;
        let alphanumeric = || id.bytes().all(|b| b.is_ascii_alphanumeric());
        let url = match property {
            "P3579" if number(id.strip_prefix("u/").unwrap_or(id)) => {
                format!("{base}u/{}", id.trim_start_matches("u/"))
            }
            "P3579"
                if (1..=64).contains(&id.len())
                    && alphanumeric()
                    && id.bytes().any(|b| b.is_ascii_alphabetic()) =>
            {
                format!("{base}{id}")
            }
            "P1902"
                if id.len() == 22 && matches!(id.as_bytes()[0], b'0'..=b'7') && alphanumeric() =>
            {
                format!("{base}{id}")
            }
            "P10410" if (1..=64).contains(&id.len()) && alphanumeric() => format!("{base}{id}"),
            "P3553" if id.len() >= 8 && number(id) => format!("{base}{id}"),
            "P6455" | "P8672" if number(id) => format!("{base}{id}"),
            _ => return None,
        };
        Some((platform, url))
    });
    accounts.chain(additional)
}

impl Domain {
    fn properties(self) -> impl Iterator<Item = (&'static str, &'static str)> {
        PROPERTIES
            .into_iter()
            .map(move |(ns, props)| (ns, props[self as usize]))
            .chain((self == Self::Person).then_some(("douban_personage", "P12836")))
    }
    pub fn accepts(self, e: &Value) -> bool {
        let classes = refs(e, "P31").collect::<Vec<_>>();
        // An episode or season can also carry a broader series class.
        if classes
            .iter()
            .any(|c| matches!(*c, "Q21191270" | "Q3464665"))
        {
            return false;
        }
        let human = classes.contains(&"Q5");
        let movie = classes.iter().any(|c| {
            matches!(
                *c,
                "Q11424" | "Q202866" | "Q506240" | "Q24869" | "Q24862" | "Q229390"
            )
        });
        let tv = classes.iter().any(|c| {
            matches!(
                *c,
                "Q5398426" | "Q581714" | "Q1259759" | "Q63952888" | "Q117467246" | "Q1366112"
            )
        });
        match self {
            Self::Movie => movie && !tv && !human,
            Self::Tv => tv && !movie && !human,
            Self::Person => human && !movie && !tv,
        }
    }
    fn valid(self, ns: &str, value: &str) -> bool {
        match ns {
            "wikidata" => qid(value),
            "imdb" => value
                .strip_prefix(if self == Self::Person { "nm" } else { "tt" })
                .is_some_and(|s| {
                    (7..=8).contains(&s.len())
                        && s.bytes().all(|b| b.is_ascii_digit())
                        && s.bytes().any(|b| b != b'0')
                }),
            _ => number(value),
        }
    }
    pub fn ids(self, e: &Value) -> Vec<ExternalId> {
        let Some(id) = e["id"].as_str().filter(|id| qid(id)) else {
            return vec![];
        };
        let mut ids = vec![ExternalId {
            namespace: "wikidata".into(),
            value: id.into(),
        }];
        for (ns, property) in self.properties() {
            // A part's ID or a time-bounded historical ID cannot identify the whole item.
            let mut found = best_statements(e, property)
                .filter(|s| {
                    s["qualifiers"].get("P518").is_none() && s["qualifiers"].get("P582").is_none()
                })
                .filter_map(|s| s["mainsnak"]["datavalue"]["value"].as_str())
                .filter(|s| self.valid(ns, s));
            if let Some(first) = found.next()
                && found.all(|v| v == first)
            {
                ids.push(ExternalId {
                    namespace: ns.into(),
                    value: first.into(),
                });
            }
        }
        ids
    }

    pub fn lookup(
        self,
        source: &ExternalId,
        langs: &[String],
    ) -> Result<Option<Value>, ExtensionError> {
        let ns = source.namespace.to_ascii_lowercase();
        let value = source.value.trim();
        if !self.valid(&ns, value) {
            return Ok(None);
        }
        let candidates = if ns == "wikidata" {
            vec![value.to_owned()]
        } else if let Some((_, p)) = self.properties().find(|(name, _)| *name == ns) {
            api::reverse(p, value)?
        } else {
            return Ok(None);
        };
        let ids = candidates.iter().map(String::as_str).collect::<Vec<_>>();
        let props = if langs.is_empty() {
            "claims"
        } else if self == Self::Person {
            "claims|labels|aliases|descriptions|sitelinks|sitelinks/urls"
        } else {
            "claims|labels|descriptions"
        };
        let items = api::entities(&ids, langs, props)?;
        Ok(self.select(items, &ns, value))
    }
    fn select(self, items: Vec<Value>, ns: &str, value: &str) -> Option<Value> {
        let mut matched = items.into_iter().filter(|e| {
            self.accepts(e)
                && self
                    .ids(e)
                    .iter()
                    .any(|id| id.namespace == ns && id.value == value)
        });
        let first = matched.next()?;
        matched.next().is_none().then_some(first)
    }
    fn resolve(
        self,
        source: ExternalId,
        targets: Vec<String>,
    ) -> Result<Vec<ExternalId>, ExtensionError> {
        if !targets.iter().any(|t| {
            !t.eq_ignore_ascii_case(&source.namespace)
                && (t.eq_ignore_ascii_case("wikidata")
                    || self.properties().any(|(ns, _)| t.eq_ignore_ascii_case(ns)))
        }) {
            return Ok(vec![]);
        }
        let Some(entity) = self.lookup(&source, &[])? else {
            return Ok(vec![]);
        };
        Ok(self
            .ids(&entity)
            .into_iter()
            .filter(|id| {
                !id.namespace.eq_ignore_ascii_case(&source.namespace)
                    && targets
                        .iter()
                        .any(|t| t.eq_ignore_ascii_case(&id.namespace))
            })
            .collect())
    }
}
impl IdentityGuest for Wikidata {
    fn resolve(query: IdentityQuery) -> Result<Vec<ExternalId>, ExtensionError> {
        Domain::from(query.kind).resolve(query.source, query.targets)
    }
    fn resolve_person(query: PersonIdentityQuery) -> Result<Vec<ExternalId>, ExtensionError> {
        Domain::Person.resolve(query.source, query.targets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn douban_personage_and_celebrity_numbers_are_not_interchangeable() {
        let statement = |v: Value| json!({"rank":"normal","mainsnak":{"datavalue":{"value":v}}});
        let human = |qid: &str, old: &str, new: &str| {
            json!({"id":qid,"claims":{
                "P31":[statement(json!({"id":"Q5"}))], "P5284":[statement(json!(old))], "P12836":[statement(json!(new))]
            }})
        };
        let items = vec![
            human("Q38111", "1041029", "27246784"),
            human("Q2", "27246784", "1041029"),
        ];
        for (ns, expected) in [("douban", "Q38111"), ("douban_personage", "Q2")] {
            assert_eq!(
                Domain::Person.select(items.clone(), ns, "1041029").unwrap()["id"],
                expected
            );
        }
        assert!(!Domain::Movie.properties().any(|(_, p)| p == "P12836"));
        assert!(!Domain::Tv.properties().any(|(_, p)| p == "P12836"));
    }

    #[test]
    fn partial_historical_and_ambiguous_ids_cannot_match_a_series() {
        let claim = |v: Value| json!({"rank":"normal","mainsnak":{"datavalue":{"value":v}}});
        let mut series = json!({"id":"Q1079","claims":{
            "P31":[claim(json!({"id":"Q5398426"}))],
            "P345":[claim(json!("tt123456789")),claim(json!("tt0000000"))],
            "P4983":[claim(json!("123")),claim(json!("456"))],
            "P4835":[claim(json!("789"))],
            "P5732":[claim(json!("321"))]
        }});
        series["claims"]["P4835"][0]["qualifiers"] = json!({"P518":[{"property":"P518"}]});
        series["claims"]["P5732"][0]["qualifiers"] = json!({"P582":[{"property":"P582"}]});
        assert_eq!(Domain::Tv.ids(&series).len(), 1);
        assert!(
            Domain::Tv
                .select(vec![series.clone()], "tvdb", "789")
                .is_none()
        );
        series["claims"]["P31"]
            .as_array_mut()
            .unwrap()
            .push(claim(json!({"id":"Q3464665"})));
        assert!(!Domain::Tv.accepts(&series));
    }

    #[test]
    fn verify_reverse_hits_and_exclude_characters_and_other_domains() {
        let statement = |v: Value| json!({"rank":"normal","mainsnak":{"datavalue":{"value":v}}});
        let human = json!({"id":"Q38111","claims":{
            "P31":[statement(json!({"id":"Q5"}))],"P345":[statement(json!("nm0000138")),statement(json!("tt1234567"))],
            "P6296":[statement(json!("12"))],"P4983":[statement(json!("13"))],"P4985":[statement(json!("14"))]
        }});
        assert!(!Domain::Tv.accepts(&human));
        let ids = Domain::Person.ids(&human);
        assert_eq!(
            ids.iter().map(|id| id.value.as_str()).collect::<Vec<_>>(),
            ["Q38111", "nm0000138", "14"]
        );
        let mut other = human.clone();
        other["id"] = json!("Q2");
        assert!(
            Domain::Person
                .select(vec![human.clone(), other], "tmdb", "14")
                .is_none()
        );
        assert!(
            Domain::Person
                .select(vec![human], "imdb", "nm0000001")
                .is_none()
        );
    }
}
