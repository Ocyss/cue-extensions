use cue_extension_sdk::{
    AirSchedule, CreditRole, CustomField, CustomFieldKind, ScrapedCredit, ScrapedEpisode, ScrapedMedia, ScrapedRating,
    ScrapedSeason, SeriesStatus,
    prelude::{ExternalId, MediaKind},
};

pub struct CatalogEntry {
    pub id: &'static str,
    pub kind: MediaKind,
    pub title_zh: &'static str,
    pub title_en: &'static str,
    pub original_title: &'static str,
    pub aliases: &'static [&'static str],
    pub year: i32,
    pub premiered: &'static str,
    pub runtime_seconds: i64,
    pub plot: &'static str,
    pub genres: &'static [&'static str],
    pub countries: &'static [&'static str],
    pub language: &'static str,
    pub studios: &'static [&'static str],
    pub rating: f64,
    pub votes: i64,
    pub tmdb_id: &'static str,
    pub imdb_id: &'static str,
    pub douban_id: &'static str,
    pub director: &'static str,
    pub actors: &'static [(&'static str, &'static str)],
    pub seasons: &'static [SeasonEntry],
}

pub struct SeasonEntry {
    pub number: i32,
    pub title_zh: &'static str,
    pub title_en: &'static str,
    pub premiered: &'static str,
    pub episode_count: i32,
    pub named_episodes: &'static [(i32, &'static str, &'static str, &'static str)],
}

pub static CATALOG: &[CatalogEntry] = &[
    CatalogEntry {
        id: "mock-movie-interstellar",
        kind: MediaKind::Movie,
        title_zh: "星际穿越",
        title_en: "Interstellar",
        original_title: "Interstellar",
        aliases: &["星际穿越", "interstellar", "星际启示录", "xingjichuanyue"],
        year: 2014,
        premiered: "2014-11-07",
        runtime_seconds: 10140,
        plot: "近未来的地球黄沙遍野，小麦、秋葵等基础农作物相继因枯萎病灭绝，人类不再像从前那样仰望星空，放纵想象力和灵感的迸发，而是每日在沙尘暴的肆虐下倒数着所剩不多的光景。",
        genres: &["sci_fi", "drama", "adventure"],
        countries: &["US", "GB"],
        language: "en",
        studios: &["Paramount Pictures", "Syncopy"],
        rating: 9.4,
        votes: 1980000,
        tmdb_id: "157336",
        imdb_id: "tt0816692",
        douban_id: "1889243",
        director: "Christopher Nolan",
        actors: &[
            ("Matthew McConaughey", "Joseph Cooper"),
            ("Anne Hathaway", "Dr. Amelia Brand"),
            ("Jessica Chastain", "Murphy Cooper"),
        ],
        seasons: &[],
    },
    CatalogEntry {
        id: "mock-movie-inception",
        kind: MediaKind::Movie,
        title_zh: "盗梦空间",
        title_en: "Inception",
        original_title: "Inception",
        aliases: &["盗梦空间", "inception", "全面启动", "daomengkongjian"],
        year: 2010,
        premiered: "2010-07-16",
        runtime_seconds: 8880,
        plot: "道姆·柯布与同事阿瑟和纳什在一次针对日本能源大亨齐藤的盗梦行动中失败，反被齐藤利用，接受了一项几乎不可能的任务：植入想法。",
        genres: &["sci_fi", "action", "thriller"],
        countries: &["US", "GB"],
        language: "en",
        studios: &["Warner Bros. Pictures", "Syncopy"],
        rating: 9.4,
        votes: 2150000,
        tmdb_id: "27205",
        imdb_id: "tt1375666",
        douban_id: "3541415",
        director: "Christopher Nolan",
        actors: &[
            ("Leonardo DiCaprio", "Dom Cobb"),
            ("Joseph Gordon-Levitt", "Arthur"),
            ("Elliot Page", "Ariadne"),
        ],
        seasons: &[],
    },
    CatalogEntry {
        id: "mock-movie-spirited-away",
        kind: MediaKind::Movie,
        title_zh: "千与千寻",
        title_en: "Spirited Away",
        original_title: "千と千尋の神隠し",
        aliases: &[
            "千与千寻",
            "spirited away",
            "千と千尋の神隠し",
            "sen to chihiro no kamikakushi",
            "神隐少女",
        ],
        year: 2001,
        premiered: "2001-07-20",
        runtime_seconds: 7500,
        plot: "千寻和爸爸妈妈一同驱车前往新家，在郊外的小路上不慎进入了神秘的隧道，闯入了神灵的奇异世界。",
        genres: &["animation", "fantasy", "family"],
        countries: &["JP"],
        language: "ja",
        studios: &["Studio Ghibli"],
        rating: 9.4,
        votes: 2300000,
        tmdb_id: "129",
        imdb_id: "tt0245429",
        douban_id: "1291561",
        director: "宫崎骏",
        actors: &[("柊瑠美", "荻野千寻"), ("入野自由", "白龙")],
        seasons: &[],
    },
    CatalogEntry {
        id: "mock-movie-wandering-earth-2",
        kind: MediaKind::Movie,
        title_zh: "流浪地球2",
        title_en: "The Wandering Earth II",
        original_title: "流浪地球2",
        aliases: &[
            "流浪地球2",
            "流浪地球 2",
            "the wandering earth ii",
            "the wandering earth 2",
            "wandering earth 2",
        ],
        year: 2023,
        premiered: "2023-01-22",
        runtime_seconds: 10380,
        plot: "太阳即将毁灭，人类在地球表面建造出巨大的推进器，寻找新的家园。然而宇宙之路危机四伏，流浪地球时代的年轻人再次挺身而出。",
        genres: &["sci_fi", "action", "adventure"],
        countries: &["CN"],
        language: "zh",
        studios: &["中影集团", "郭帆影业"],
        rating: 8.3,
        votes: 1320000,
        tmdb_id: "842675",
        imdb_id: "tt13539646",
        douban_id: "35267208",
        director: "郭帆",
        actors: &[("吴京", "刘培强"), ("刘德华", "图恒宇"), ("李雪健", "周喆直")],
        seasons: &[],
    },
    CatalogEntry {
        id: "mock-movie-shawshank",
        kind: MediaKind::Movie,
        title_zh: "肖申克的救赎",
        title_en: "The Shawshank Redemption",
        original_title: "The Shawshank Redemption",
        aliases: &[
            "肖申克的救赎",
            "the shawshank redemption",
            "shawshank redemption",
            "刺激1995",
        ],
        year: 1994,
        premiered: "1994-09-23",
        runtime_seconds: 8520,
        plot: "银行家安迪被冤枉入狱，在肖申克监狱的漫长岁月中始终怀抱希望，最终完成自我救赎。",
        genres: &["drama", "crime"],
        countries: &["US"],
        language: "en",
        studios: &["Castle Rock Entertainment"],
        rating: 9.7,
        votes: 3000000,
        tmdb_id: "278",
        imdb_id: "tt0111161",
        douban_id: "1292052",
        director: "Frank Darabont",
        actors: &[("Tim Robbins", "Andy Dufresne"), ("Morgan Freeman", "Red")],
        seasons: &[],
    },
    CatalogEntry {
        id: "mock-tv-frieren",
        kind: MediaKind::Tv,
        title_zh: "葬送的芙莉莲",
        title_en: "Frieren: Beyond Journey's End",
        original_title: "葬送のフリーレン",
        aliases: &[
            "葬送的芙莉莲",
            "葬送のフリーレン",
            "frieren",
            "frieren beyond journeys end",
            "sousou no frieren",
            "芙莉莲",
        ],
        year: 2023,
        premiered: "2023-09-29",
        runtime_seconds: 1440,
        plot: "打倒魔王的勇者一行人凯旋归来，拥有漫长寿命的精灵魔法使芙莉莲在昔日伙伴离世后，踏上了重新认识人类的旅途。",
        genres: &["animation", "adventure", "drama", "fantasy"],
        countries: &["JP"],
        language: "ja",
        studios: &["MADHOUSE"],
        rating: 9.5,
        votes: 220000,
        tmdb_id: "209867",
        imdb_id: "tt22248376",
        douban_id: "36087495",
        director: "斋藤圭一郎",
        actors: &[("种崎敦美", "芙莉莲"), ("市之濑加那", "菲伦")],
        seasons: &[
            SeasonEntry {
                number: 1,
                title_zh: "第 1 季",
                title_en: "Season 1",
                premiered: "2023-09-29",
                episode_count: 28,
                named_episodes: &[
                    (1, "冒险的终点", "The Journey's End", "2023-09-29"),
                    (2, "没必要非得是魔法", "It Didn't Have to Be Magic...", "2023-09-29"),
                    (3, "杀人魔法", "Killing Magic", "2023-09-29"),
                    (4, "灵魂长眠之地", "The Land Where Souls Rest", "2023-09-29"),
                    (5, "死者的幻影", "Phantoms of the Dead", "2023-10-06"),
                    (28, "重逢之时也会难为情", "It Would Be Embarrassing When We Met Again", "2024-03-22"),
                ],
            },
            SeasonEntry {
                number: 2,
                title_zh: "第 2 季",
                title_en: "Season 2",
                premiered: "2026-01-16",
                episode_count: 12,
                named_episodes: &[
                    (1, "北境旅途再启", "The Northern Road Resumes", "2026-01-16"),
                    (2, "黄金乡的回响", "Echoes of El Dorado", "2026-01-23"),
                ],
            },
        ],
    },
    CatalogEntry {
        id: "mock-tv-breaking-bad",
        kind: MediaKind::Tv,
        title_zh: "绝命毒师",
        title_en: "Breaking Bad",
        original_title: "Breaking Bad",
        aliases: &["绝命毒师", "breaking bad", "制毒师", "juemingdushi"],
        year: 2008,
        premiered: "2008-01-20",
        runtime_seconds: 2880,
        plot: "新墨西哥州高中化学教师沃尔特·怀特确诊肺癌晚期后，为了给家人留下遗产，与昔日学生杰西走上了制毒的不归路。",
        genres: &["drama", "crime", "thriller"],
        countries: &["US"],
        language: "en",
        studios: &["AMC", "High Bridge Productions"],
        rating: 9.6,
        votes: 480000,
        tmdb_id: "1396",
        imdb_id: "tt0903747",
        douban_id: "2373195",
        director: "Vince Gilligan",
        actors: &[
            ("Bryan Cranston", "Walter White"),
            ("Aaron Paul", "Jesse Pinkman"),
        ],
        seasons: &[
            SeasonEntry {
                number: 1,
                title_zh: "第 1 季",
                title_en: "Season 1",
                premiered: "2008-01-20",
                episode_count: 7,
                named_episodes: &[
                    (1, "试播集", "Pilot", "2008-01-20"),
                    (2, "瓮中之鳖", "Cat's in the Bag...", "2008-01-27"),
                    (3, "袋中之猫", "...And the Bag's in the River", "2008-02-10"),
                ],
            },
            SeasonEntry {
                number: 2,
                title_zh: "第 2 季",
                title_en: "Season 2",
                premiered: "2009-03-08",
                episode_count: 13,
                named_episodes: &[
                    (1, "七三七", "Seven Thirty-Seven", "2009-03-08"),
                    (2, "烤熟", "Grilled", "2009-03-15"),
                ],
            },
        ],
    },
    CatalogEntry {
        id: "mock-tv-three-body",
        kind: MediaKind::Tv,
        title_zh: "三体",
        title_en: "Three-Body",
        original_title: "三体",
        aliases: &["三体", "three body", "three-body", "santi"],
        year: 2023,
        premiered: "2023-01-15",
        runtime_seconds: 2700,
        plot: "2007年，地球基础科学出现了异常的扰动，纳米科学家汪淼与刑警史强联手调查科学边界与神秘的《三体》游戏。",
        genres: &["sci_fi", "drama", "mystery"],
        countries: &["CN"],
        language: "zh",
        studios: &["企鹅影视", "灵河文化"],
        rating: 8.7,
        votes: 450000,
        tmdb_id: "197067",
        imdb_id: "tt20242042",
        douban_id: "26647087",
        director: "杨磊",
        actors: &[("张鲁一", "汪淼"), ("于和伟", "史强")],
        seasons: &[SeasonEntry {
            number: 1,
            title_zh: "第 1 季",
            title_en: "Season 1",
            premiered: "2023-01-15",
            episode_count: 30,
            named_episodes: &[
                (1, "第 1 集", "Episode 1", "2023-01-15"),
                (2, "第 2 集", "Episode 2", "2023-01-15"),
            ],
        }],
    },
    CatalogEntry {
        id: "mock-tv-planet-earth",
        kind: MediaKind::Tv,
        title_zh: "地球脉动",
        title_en: "Planet Earth",
        original_title: "Planet Earth",
        aliases: &["地球脉动", "planet earth", "行星地球"],
        year: 2006,
        premiered: "2006-03-05",
        runtime_seconds: 3000,
        plot: "BBC 倾力打造的自然历史纪录片，以前所未有的高空与微距镜头展现地球壮丽的生态系统。",
        genres: &["documentary"],
        countries: &["GB"],
        language: "en",
        studios: &["BBC"],
        rating: 9.7,
        votes: 260000,
        tmdb_id: "1044",
        imdb_id: "tt0795176",
        douban_id: "1870436",
        director: "Alastair Fothergill",
        actors: &[("David Attenborough", "Narrator")],
        seasons: &[SeasonEntry {
            number: 1,
            title_zh: "第 1 季",
            title_en: "Season 1",
            premiered: "2006-03-05",
            episode_count: 11,
            named_episodes: &[
                (1, "两极之间", "From Pole to Pole", "2006-03-05"),
                (2, "雄伟高山", "Mountains", "2006-03-12"),
            ],
        }],
    },
];

impl CatalogEntry {
    /// Resolves `(season, episode)` against this catalog entry, converting absolute
    /// anime episode numbers (e.g. S1E29 -> S2E1) when seasons are defined.
    pub fn resolve_season_episode(
        &self,
        season: Option<i32>,
        episode: Option<i32>,
    ) -> (Option<i32>, Option<i32>) {
        if self.kind != MediaKind::Tv {
            return (None, None);
        }
        let Some(ep) = episode else {
            return (season, None);
        };
        if ep <= 0 {
            return (season.or(Some(0)), Some(ep));
        }
        let requested_season = season.unwrap_or(1);
        if requested_season == 0 {
            return (Some(0), Some(ep));
        }

        // If the episode fits within the requested season, keep it directly.
        if let Some(s) = self.seasons.iter().find(|s| s.number == requested_season)
            && ep <= s.episode_count
        {
            return (Some(requested_season), Some(ep));
        }

        // Otherwise, attempt absolute episode mapping across seasons (e.g. ep 29 -> S2E1).
        if requested_season == 1 && !self.seasons.is_empty() {
            let mut remaining = ep;
            for s in self.seasons.iter().filter(|s| s.number > 0) {
                if remaining <= s.episode_count {
                    return (Some(s.number), Some(remaining));
                }
                remaining -= s.episode_count;
            }
        }

        (Some(requested_season), Some(ep))
    }

    pub fn to_scraped_media(
        &self,
        prefer_en: bool,
        season: Option<i32>,
        episode: Option<i32>,
    ) -> ScrapedMedia {
        let title = if prefer_en {
            self.title_en
        } else {
            self.title_zh
        };
        let (resolved_s, resolved_e) = self.resolve_season_episode(season, episode);

        let build_season = |s: &SeasonEntry, abs_offset: i32| -> ScrapedSeason {
            let mut eps = Vec::new();
            for ep_num in 1..=s.episode_count {
                let named = s.named_episodes.iter().find(|e| e.0 == ep_num);
                let (ep_title, ep_premiered) = match named {
                    Some((_, zh, en_t, air)) => (
                        if prefer_en { *en_t } else { *zh }.to_owned(),
                        Some((*air).to_owned()),
                    ),
                    None => (
                        if prefer_en {
                            format!("Episode {ep_num}")
                        } else {
                            format!("第 {ep_num} 集")
                        },
                        None,
                    ),
                };
                eps.push(ScrapedEpisode {
                    season_number: s.number,
                    episode_number: ep_num,
                    absolute_number: Some(abs_offset + ep_num),
                    title: ep_title,
                    plot: None,
                    premiered: ep_premiered,
                    runtime_seconds: Some(self.runtime_seconds),
                    rating: None,
                    still_url: None,
                    custom_fields: Vec::new(),
                });
            }
            ScrapedSeason {
                season_number: s.number,
                title: if prefer_en { s.title_en } else { s.title_zh }.to_owned(),
                plot: None,
                premiered: Some(s.premiered.to_owned()),
                expected_episode_count: Some(s.episode_count.max(0) as u32),
                poster_url: None,
                episodes: eps,
                custom_fields: Vec::new(),
            }
        };

        let mut all_seasons = Vec::new();
        let mut abs_running = 0i32;
        for s in self.seasons {
            all_seasons.push(build_season(s, abs_running));
            abs_running += s.episode_count.max(0);
        }

        let scraped_season = resolved_s.map(|sn| {
            all_seasons
                .iter()
                .find(|s| s.season_number == sn)
                .cloned()
                .unwrap_or_else(|| ScrapedSeason {
                    season_number: sn,
                    title: if prefer_en {
                        format!("Season {sn}")
                    } else {
                        format!("第 {sn} 季")
                    },
                    plot: None,
                    premiered: None,
                    expected_episode_count: None,
                    poster_url: None,
                    episodes: Vec::new(),
                    custom_fields: Vec::new(),
                })
        });

        let scraped_episode = match (resolved_s, resolved_e) {
            (Some(sn), Some(en)) => scraped_season
                .as_ref()
                .and_then(|s| s.episodes.iter().find(|e| e.episode_number == en).cloned())
                .or_else(|| {
                    Some(ScrapedEpisode {
                        season_number: sn,
                        episode_number: en,
                        absolute_number: None,
                        title: if prefer_en {
                            format!("Episode {en}")
                        } else {
                            format!("第 {en} 集")
                        },
                        plot: None,
                        premiered: None,
                        runtime_seconds: Some(self.runtime_seconds),
                        rating: None,
                        still_url: None,
                        custom_fields: Vec::new(),
                    })
                }),
            _ => None,
        };

        let mut credits = vec![ScrapedCredit {
            name: self.director.to_owned(),
            role: CreditRole::Director,
            character: None,
            external_ids: vec![],
            original_name: None,
            profile_url: None,
        }];
        for (name, character) in self.actors {
            credits.push(ScrapedCredit {
                name: (*name).to_owned(),
                role: CreditRole::Actor,
                character: Some((*character).to_owned()),
                external_ids: vec![],
                original_name: None,
                profile_url: None,
            });
        }

        ScrapedMedia {
            kind: self.kind,
            primary_external_id: self.id.to_owned(),
            title: title.to_owned(),
            original_title: Some(self.original_title.to_owned()),
            plot: Some(self.plot.to_owned()),
            outline: None,
            tagline: None,
            release_year: Some(self.year),
            premiered: Some(self.premiered.to_owned()),
            runtime_seconds: Some(self.runtime_seconds),
            content_rating: None,
            genres: self.genres.iter().map(|g| (*g).to_owned()).collect(),
            tags: Vec::new(),
            countries: self.countries.iter().map(|c| (*c).to_owned()).collect(),
            original_language: Some(self.language.to_owned()),
            studios: self.studios.iter().map(|s| (*s).to_owned()).collect(),
            ratings: vec![ScrapedRating {
                provider: "local_mock".to_owned(),
                value: self.rating,
                max_value: Some(10.0),
                vote_count: Some(self.votes),
            }],
            external_ids: vec![
                ExternalId {
                    namespace: "local_mock".to_owned(),
                    value: self.id.to_owned(),
                },
                ExternalId {
                    namespace: "tmdb".to_owned(),
                    value: self.tmdb_id.to_owned(),
                },
                ExternalId {
                    namespace: "imdb".to_owned(),
                    value: self.imdb_id.to_owned(),
                },
                ExternalId {
                    namespace: "douban".to_owned(),
                    value: self.douban_id.to_owned(),
                },
            ],
            credits,
            poster_url: None,
            backdrop_url: None,
            logo_url: None,
            artworks: Vec::new(),
            status: (self.kind == MediaKind::Tv).then_some(if self.id == "mock-tv-frieren" {
                SeriesStatus::Airing
            } else {
                SeriesStatus::Ended
            }),
            total_seasons: (self.kind == MediaKind::Tv).then_some(self.seasons.len() as u32),
            total_episodes: (self.kind == MediaKind::Tv).then_some(
                self.seasons
                    .iter()
                    .map(|s| s.episode_count.max(0) as u32)
                    .sum(),
            ),
            last_aired_date: self
                .seasons
                .iter()
                .flat_map(|s| s.named_episodes.iter().map(|e| e.3))
                .max()
                .map(ToOwned::to_owned),
            next_air_date: (self.id == "mock-tv-frieren").then(|| "2027-01-15".to_owned()),
            air_schedule: (self.id == "mock-tv-frieren").then(|| AirSchedule {
                weekdays: vec![5],
                time: Some("23:00".to_owned()),
                timezone: Some("Asia/Tokyo".to_owned()),
            }),
            seasons: all_seasons,
            season: scraped_season,
            episode: scraped_episode,
            custom_fields: vec![CustomField {
                key: "catalog_source".to_owned(),
                label: Some("本地片库".to_owned()),
                value: self.id.to_owned(),
                kind: Some(CustomFieldKind::Badge),
            }],
        }
    }

    pub fn build_season_guide(&self, season_number: i32, prefer_en: bool) -> Option<ScrapedSeason> {
        let media = self.to_scraped_media(prefer_en, Some(season_number), None);
        media
            .seasons
            .into_iter()
            .find(|s| s.season_number == season_number)
    }
}
