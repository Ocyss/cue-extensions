//! Upstream Douban API wire-protocol constants and parsing helpers.
//!
//! Douban's Rexxar `recent_hot` API and duration strings do not expose numeric enums
//! for certain category/filter parameters or Chinese minute labels. Those upstream
//! wire-protocol literals are intentionally isolated in this module.

pub const REXXAR_BASE: &str = "https://m.douban.com/rexxar/api/v2";
pub const MOBILE_HOST: &str = "https://m.douban.com";
pub const DESKTOP_HOST: &str = "https://movie.douban.com";

pub const ALLOWED_COOKIE_ORIGINS: &[&str] = &["https://m.douban.com/", "https://movie.douban.com/"];

// Desktop interstitials expose localized page titles instead of status codes.
pub const RISK_TITLES: &[&str] = &[
    "安全验证",
    "访问异常",
    "检测到有异常请求",
    "访问频繁",
    "请求异常",
    "访问验证",
    "异常请求",
    "访问受限",
    "请求过于频繁",
    "验证码",
];
pub const LOGIN_TITLE: &str = "登录";

pub const LOGIN_REDIRECT_MARKER: &str = "accounts.douban.com/passport/login";
pub const SECURITY_CHALLENGE_MARKER: &str = "sec.douban.com";

/// Upstream Rexxar `recent_hot/movie` category tokens (no numeric enum provided by Douban).
pub const CAT_HOT: &str = "热门";
pub const CAT_LATEST: &str = "最新";
pub const CAT_TOP_RATED: &str = "豆瓣高分";
pub const CAT_HIDDEN_GEM: &str = "冷门佳片";

/// Upstream Rexxar `recent_hot/movie` region filter tokens (no numeric enum provided by Douban).
pub const FILTER_ALL: &str = "全部";
pub const FILTER_CHINESE: &str = "华语";
pub const FILTER_WESTERN: &str = "欧美";
pub const FILTER_KOREAN: &str = "韩国";
pub const FILTER_JAPANESE: &str = "日本";

/// Upstream Chinese minute unit returned in `durations[]` (e.g. `"45分钟"`).
const DURATION_MINUTE_ZH: &str = "分钟";

// Rexxar celebrity.extra.info only provides localized labels, not field IDs.
pub fn person_field(label: &str) -> Option<&'static str> {
    match label.trim() {
        "性别" => Some("gender"),
        "出生日期" => Some("birthday"),
        "去世日期" => Some("deathday"),
        "出生地" => Some("place_of_birth"),
        "更多中文名" | "更多外文名" => Some("aliases"),
        key if imdb_label(key) => Some("imdb"),
        _ => None,
    }
}

// Celebrity profiles expose localized strings instead of a gender enum.
pub fn person_gender(value: &str) -> Option<String> {
    match value.trim() {
        "男" | "male" | "M" => Some("male".into()),
        "女" | "female" | "F" => Some("female".into()),
        _ => None,
    }
}

/// Normalizes Douban Rexxar `celebrities` `character` field (e.g. `"饰 郑羽"`, `"配音 xxx"`),
/// stripping localized role prefixes and ignoring generic role-only labels.
pub fn parse_character_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if matches!(trimmed, "演员" | "导演" | "编剧" | "制片人" | "配音" | "自己") {
        return None;
    }
    let cleaned = trimmed
        .strip_prefix("饰 ")
        .or_else(|| trimmed.strip_prefix("饰"))
        .or_else(|| trimmed.strip_prefix("配音 "))
        .or_else(|| trimmed.strip_prefix("配音"))
        .map(str::trim)
        .unwrap_or(trimmed);
    if cleaned.is_empty() || matches!(cleaned, "演员" | "导演" | "编剧" | "制片人") {
        None
    } else {
        Some(cleaned.to_owned())
    }
}

pub fn h5_url(sid: &str) -> String {
    format!("https://www.douban.com/doubanapp/h5/movie/{sid}/desc")
}

// H5 exposes localized table headings rather than machine-readable field keys.
pub fn imdb_label(label: &str) -> bool {
    label.eq_ignore_ascii_case("imdb") || label.eq_ignore_ascii_case("imdb编号")
}

pub const H5_SEASON_LABELS: &[&str] = &["季数", "季", "第几季"];
pub const H5_TV_LABELS: &[&str] = &["单集片长", "集数", "首播", "每集"];
pub const H5_MOVIE_LABELS: &[&str] = &["上映日期", "上映"];

/// Canonical external web URL for a Douban subject.
pub fn subject_web_url(sid: &str) -> String {
    format!("{DESKTOP_HOST}/subject/{sid}/")
}

/// Extracts a numeric Douban subject ID from either a raw numeric string
/// or a Douban URL containing `/subject/{sid}`.
pub fn extract_subject_id(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let id = if raw.contains('/') {
        let path = raw.split(['?', '#']).next()?;
        if let Some(h5) = path.strip_prefix("https://www.douban.com/doubanapp/h5/movie/") {
            let id = h5.trim_end_matches('/').strip_suffix("/desc")?;
            return (!id.is_empty()
                && !id.starts_with('0')
                && id.bytes().all(|b| b.is_ascii_digit()))
            .then(|| id.to_owned());
        }
        let path = path
            .strip_prefix("https://movie.douban.com/subject/")
            .or_else(|| path.strip_prefix("https://m.douban.com/movie/subject/"))
            .or_else(|| path.strip_prefix("/subject/"))?;
        path.strip_suffix('/').unwrap_or(path)
    } else {
        raw
    };
    (!id.starts_with('0') && !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        .then(|| id.to_owned())
}

// Douban titles can carry localized season labels without a numeric season field.
pub fn season_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    lower.contains("season")
        || lower.contains('季')
        || lower.contains('第') && lower.contains('集')
        || lower.split_whitespace().any(|part| {
            part.strip_prefix('s')
                .is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()))
        })
}

/// Parses an explicit minute-based duration string (e.g. `"45分钟"`, `"142min"`) into seconds.
/// Returns `None` if no explicit minute value is present; never multiplies by episode count.
pub fn parse_duration_seconds(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let has_minute_unit =
        trimmed.contains(DURATION_MINUTE_ZH) || lower.contains("min") || lower.ends_with('m');
    if !has_minute_unit {
        return None;
    }
    let mut digits = String::new();
    for ch in trimmed.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else if !digits.is_empty() {
            break;
        }
    }
    let mins: i64 = digits.parse().ok()?;
    if mins > 0 && mins <= 24 * 60 {
        Some(mins * 60)
    } else {
        None
    }
}

/// Strips trailing region parentheses from a Douban pubdate entry, e.g.
/// `"2023-01-15(中国大陆)"` -> `"2023-01-15"`.
pub fn strip_pubdate_region(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .split(['(', '（'])
        .next()
        .map(str::trim)
        .unwrap_or(trimmed)
}

/// Strips Unicode directional control characters and an optional trailing `(YYYY)` year
/// suffix when it matches `release_year` (used for desktop `subject_abstract` matching).
pub fn normalize_abstract_title(title: &str, release_year: Option<i32>) -> String {
    let cleaned: String = title
        .chars()
        .filter(|c| {
            !matches!(
                *c,
                '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
            )
        })
        .collect();
    let trimmed = cleaned.trim();
    if let Some(year) = release_year {
        let suffix_ascii = format!("({year})");
        if let Some(stripped) = trimmed.strip_suffix(&suffix_ascii) {
            return stripped.trim().to_owned();
        }
        let suffix_full = format!("（{year}）");
        if let Some(stripped) = trimmed.strip_suffix(&suffix_full) {
            return stripped.trim().to_owned();
        }
    }
    trimmed.to_owned()
}
