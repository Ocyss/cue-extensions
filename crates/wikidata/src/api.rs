use cue_extension_sdk::prelude::*;
use serde_json::Value;

const COOLDOWN: &str = "wikidata:cooldown";

fn request(params: &[(&str, &str)]) -> Result<Value, ExtensionError> {
    if kv_get_cached::<bool>(COOLDOWN).is_some() {
        return Err(err(ErrorCode::RateLimited, "Wikidata cooldown active"));
    }
    let raw = host::get_config();
    let config = if raw.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&raw).map_err(|e| err_invalid(format!("Invalid Wikidata config: {e}")))?
    };
    let maxlag = match config.get("maxlag") {
        None => 10,
        Some(value) => value
            .as_u64()
            .filter(|n| (1..=60).contains(n))
            .ok_or_else(|| err_invalid("maxlag must be an integer from 1 to 60"))?,
    };
    let response = HttpClient::new()
        .get("https://www.wikidata.org/w/api.php")
        .header("User-Agent", "Cue/0.1 (https://github.com/Ocyss/cue)")
        .query(&[("format", "json"), ("maxlag", &maxlag.to_string())])
        .query(params)
        .timeout_ms(15000)
        .send()
        .inspect_err(|e| {
            if e.code == ErrorCode::RateLimited {
                let _ = kv_set_cached(COOLDOWN, &true, 60000);
            }
        })?;
    let data = serde_json::from_slice::<Value>(&response.body);
    let code = data.as_ref().ok().and_then(|d| d["error"]["code"].as_str());
    if let Some(seconds) = cooldown(response.status, code, &response.headers) {
        kv_set_cached(COOLDOWN, &true, seconds * 1000)?;
        return Err(err(
            ErrorCode::RateLimited,
            format!("Wikidata busy; retry after {seconds}s"),
        ));
    }
    if response.status != 200 || code.is_some() {
        return Err(err(
            ErrorCode::Network,
            format!(
                "Wikidata HTTP {}: {}",
                response.status,
                code.unwrap_or("request failed")
            ),
        ));
    }
    data.map_err(|e| {
        err(
            ErrorCode::Network,
            format!("Invalid Wikidata response: {e}"),
        )
    })
}

fn cooldown(status: u16, code: Option<&str>, headers: &[Header]) -> Option<i64> {
    if !matches!(status, 429 | 503) && !matches!(code, Some("ratelimited" | "maxlag" | "readonly"))
    {
        return None;
    }
    Some(
        headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case("retry-after"))
            .and_then(|h| h.value.trim().parse::<i64>().ok())
            .unwrap_or(60)
            .clamp(if code == Some("maxlag") { 5 } else { 1 }, 86400),
    )
}

#[test]
fn cooldown_covers_mediawiki_errors_inside_success_responses() {
    assert_eq!(cooldown(200, Some("maxlag"), &[]), Some(60));
    let header = Header {
        name: "Retry-After".into(),
        value: "120".into(),
    };
    assert_eq!(cooldown(429, None, &[header]), Some(120));
    assert_eq!(cooldown(200, None, &[]), None);
}

pub fn entities(ids: &[&str], langs: &[String], props: &str) -> Result<Vec<Value>, ExtensionError> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let mut result = request(&[
        ("action", "wbgetentities"),
        ("ids", &ids.join("|")),
        ("props", props),
        ("languages", &langs.join("|")),
    ])?;
    let map = result["entities"]
        .as_object_mut()
        .ok_or_else(|| err(ErrorCode::Network, "Missing Wikidata entities"))?;
    Ok(ids
        .iter()
        .filter_map(|id| map.remove(*id).filter(|item| item["id"] == **id))
        .filter(|v| v.get("missing").is_none())
        .collect())
}

pub fn reverse(property: &str, value: &str) -> Result<Vec<String>, ExtensionError> {
    // Callers validate the identifier before inserting it into CirrusSearch syntax.
    let result = request(&[
        ("action", "query"),
        ("list", "search"),
        ("srnamespace", "0"),
        ("srprop", ""),
        ("srlimit", "10"),
        ("srsearch", &format!("haswbstatement:{property}={value}")),
    ])?;
    if result.get("continue").is_some() {
        return Ok(vec![]);
    }
    ids(&result["query"]["search"], "title")
}

pub fn search(title: &str, lang: &str, limit: usize) -> Result<Vec<String>, ExtensionError> {
    let result = request(&[
        ("action", "wbsearchentities"),
        ("search", title),
        ("language", lang),
        ("type", "item"),
        ("limit", &limit.to_string()),
    ])?;
    ids(&result["search"], "id")
}

fn ids(items: &Value, key: &str) -> Result<Vec<String>, ExtensionError> {
    Ok(items
        .as_array()
        .ok_or_else(|| err(ErrorCode::Network, "Missing Wikidata search results"))?
        .iter()
        .filter_map(|item| item[key].as_str())
        .filter(|s| super::qid(s))
        .map(str::to_owned)
        .collect())
}
