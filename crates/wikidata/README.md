# Wikidata for Cue

Zero-config movie, TV series and person metadata via the [Wikidata Action API](https://www.wikidata.org/w/api.php). Search sends the work title and preferred language. Lookup sends external IDs or QIDs. No API key, SPARQL service, local media file or raw path is required.

The optional `maxlag` threshold applies to health checks and scraping (1–60 seconds, default 10). [Wikimedia recommends 5 seconds](https://www.mediawiki.org/wiki/Manual:Maxlag_parameter) for background tasks. Higher thresholds are more aggressive. Lag errors trigger at least 5 seconds of cooldown but do not prevent enabling the extension.

## Identifiers

| Cue namespace      | Movie       | Series      | Human                   |
| ------------------ | ----------- | ----------- | ----------------------- |
| `wikidata`         | QID         | QID         | QID                     |
| `imdb`             | P345 (`tt`) | P345 (`tt`) | P345 (`nm`)             |
| `tmdb`             | P4947       | P4983       | P4985                   |
| `tvdb`             | P12196      | P4835       | P7920                   |
| `douban`           | P4529       | P4529       | P5284 (movie celebrity) |
| `douban_personage` | —           | —           | P12836 (personage)      |
| `bangumi`          | P5732       | P5732       | P6298                   |
| `anilist`          | P8729       | P8729       | P11227                  |
| `mal`              | P4086       | P4086       | P4084                   |
| `anidb`            | P5646       | P5646       | P5649                   |

Douban has independent numeric ID spaces. For example, Q38111 has `douban:1041029` (`movie.douban.com/celebrity/1041029/`) and `douban_personage:27246784` (`www.douban.com/personage/27246784/`). Each lookup searches and verifies only its own property; no number is copied, inferred by length or retried in the other namespace. A conversion requires both claims on the same verified human. IMDb P345 (`nm`), TMDB P4985 and TheTVDB P7920 are person identities, not social handles.

QIDs go directly to `wbgetentities`. Other sources use `haswbstatement` followed by fresh entity verification. A direct `P31` allowlist separates films, series and humans (Q5); unrecognized subclasses are skipped. Preferred statements supersede normal ones; deprecated claims, conflicting values within a namespace, ambiguous reverse hits and truncated reverse searches are not trusted. Identity extraction excludes claims qualified with P518 (applies to part) or P582 (end time). IMDb IDs require a domain-specific prefix and 7–8 digits, not all zero. Only requested targets are returned. Character, manga, season and episode IDs are not person or work IDs.

## Metadata and links

- `wbsearchentities` supplies up to 20 candidates. Automatic title matching requires one exact title or original title in that window and an exact year when supplied. Provided IDs never fall back to title guesses.
- Media details include a short description, release precision, genres, countries, production companies, credits, artwork and season/episode counts when available. Related labels are batched (up to 50 items). No season guide, ratings or broadcast schedule.
- Person lookup accepts the identifiers above, not a name search. Names follow the requested language order, regional/script fallbacks, English and Wikidata's `mul` default. Localized labels retain their language codes. Native/birth names, aliases, short descriptions (not Wikipedia biographies), gender, day-precision life dates, place of birth, occupation and Commons portrait depend on available claims.
- `homepage` uses official website P856. Person `external_links` contain Wikipedia sitelinks ordered by language preference, the verified Douban personage URL when available, and the links below. Media and person `external_ids` use the same domain-specific identity allowlist as reverse lookup. Social handles never enter `external_ids`, even when multiple works share an official account. Media details omit social accounts. The extension does not visit linked sites. Commons files have individual licenses.

### Person outbound links

| Property       | Link kind                       | Meaning                                                               |
| -------------- | ------------------------------- | --------------------------------------------------------------------- |
| P6455          | `bilibili`                      | Numeric Bilibili UID, not a video ID                                  |
| P3579          | `weibo`                         | Numeric UID, `u/UID` or alphanumeric vanity name                      |
| P2397          | `youtube`                       | YouTube channel ID, not a username                                    |
| P2003 / P2013  | `instagram` / `facebook`        | Single-segment profile handles                                        |
| P2002 / P7085  | `twitter` / `tiktok`            | X and TikTok usernames                                                |
| P1902 / P10410 | `spotify` / `qqmusic`           | Artist IDs, not listener accounts. QQ Music IDs retain leading zeros. |
| P3553 / P8672  | `zhihu_topic` / `twitter_topic` | Zhihu and X topics, **not** personal profiles                         |

[P7120](https://www.wikidata.org/wiki/Property:P7120) is a Douyin username, not the `sec_uid` required by `/user/`. It has no profile URL formatter and is skipped. Account, artist and topic properties never participate in identity resolution. Conflicting best-rank values are skipped. Property definitions and formatter URLs can be checked at `https://www.wikidata.org/wiki/Property:P…`.

## Rate limits and checks

Global API rule: one concurrent request, 500 ms minimum spacing, 60 requests/minute. HTTP 429/503 and MediaWiki `ratelimited`, `readonly` or `maxlag` activate a shared host-KV cooldown. Numeric `Retry-After` is bounded to 1–86400 seconds; the default is 60 seconds. No in-call retries.

From the repository root, run `mise exec -- cargo test --manifest-path extensions/Cargo.toml -p cue-scraper-wikidata` for offline fixtures and `mise run //ext:build` for packaging. For a live smoke test resolve IMDb `nm0000138` to `Q38111`, request `zh-CN` and `en` person labels, and verify that the same ID cannot resolve as a movie. Check `Q83495` as a movie and `Q1079` as a series. Live Wikidata statements can change.
