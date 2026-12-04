//! `web_search` tool — calls Serper. Mirrors the SPA-side implementation in
//! [src/services/tools/builtin/search/serper.ts](src/services/tools/builtin/search/serper.ts).
//!
//! When `serperApiKey` is not set but `keenableApiKey` is, the same tool calls
//! Keenable (https://docs.keenable.ai) instead and returns the same result shape.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::tools::{ToolRegistry, input_string};

const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const KEENABLE_SEARCH_URL: &str = "https://api.keenable.ai/v1/search";

#[derive(Serialize)]
struct SerperRequest<'a> {
    q: &'a str,
    num: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    tbs: Option<String>,
}

#[derive(Deserialize, Default)]
struct SerperResponse {
    #[serde(default)]
    organic: Vec<SerperResult>,
}

#[derive(Deserialize, Default)]
struct KeenableResponse {
    #[serde(default)]
    results: Vec<KeenableResult>,
}

#[derive(Deserialize, Default)]
struct KeenableResult {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    snippet: String,
}

#[derive(Debug, PartialEq)]
enum SearchBackend<'a> {
    Serper(&'a str),
    Keenable(&'a str),
}

/// Serper stays the default; Keenable is used only when it is the one key set.
fn pick_backend<'a>(
    serper_key: Option<&'a str>,
    keenable_key: Option<&'a str>,
) -> Option<SearchBackend<'a>> {
    let non_empty = |k: Option<&'a str>| k.map(str::trim).filter(|k| !k.is_empty());
    if let Some(key) = non_empty(serper_key) {
        return Some(SearchBackend::Serper(key));
    }
    non_empty(keenable_key).map(SearchBackend::Keenable)
}

#[derive(Deserialize, Default)]
struct SerperResult {
    #[serde(default)]
    title: String,
    #[serde(default)]
    link: String,
    #[serde(default)]
    snippet: String,
}

pub async fn execute(registry: &ToolRegistry, input: &Value) -> Result<String, String> {
    let query = input_string(input, "query").unwrap_or("").trim();
    if query.is_empty() {
        return Err("Missing required parameter: query".into());
    }

    let backend = pick_backend(
        registry.config.serper_api_key.as_deref(),
        registry.config.keenable_api_key.as_deref(),
    )
    .ok_or_else(|| {
        "SERPER_API_KEY not configured. Add serperApiKey (or keenableApiKey) to your config.yaml file."
            .to_string()
    })?;

    let num_results = input
        .get("num_results")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(10)
        .clamp(1, 20);

    let recency = input.get("recency").and_then(|v| v.as_str());

    let client = reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|e| format!("HTTP client init: {}", e))?;

    let hits = match backend {
        SearchBackend::Serper(api_key) => {
            search_serper(&client, api_key, query, num_results, recency).await?
        }
        SearchBackend::Keenable(api_key) => {
            search_keenable(&client, api_key, query, num_results, recency).await?
        }
    };

    if hits.is_empty() {
        return Ok(format!(r#"No results found for: "{}""#, query));
    }

    serde_json::to_string_pretty(&format_results(query, hits, num_results))
        .map_err(|e| format!("Serialization failed: {}", e))
}

/// (title, url, snippet) in provider order.
type Hit = (String, String, String);

async fn search_serper(
    client: &reqwest::Client,
    api_key: &str,
    query: &str,
    num_results: u32,
    recency: Option<&str>,
) -> Result<Vec<Hit>, String> {
    let body = SerperRequest {
        q: query,
        num: num_results,
        tbs: recency.and_then(parse_recency),
    };

    let response = client
        .post("https://google.serper.dev/search")
        .header("Content-Type", "application/json")
        .header("X-API-KEY", api_key)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Serper request failed: {}", crate::error::error_chain(&e)))?;

    if !response.status().is_success() {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        return Err(format!("Serper API error: {} {}", status, text));
    }

    let data: SerperResponse = response
        .json()
        .await
        .map_err(|e| format!("Serper JSON parse failed: {}", e))?;

    Ok(data
        .organic
        .into_iter()
        .map(|r| (r.title, r.link, r.snippet))
        .collect())
}

async fn search_keenable(
    client: &reqwest::Client,
    api_key: &str,
    query: &str,
    num_results: u32,
    recency: Option<&str>,
) -> Result<Vec<Hit>, String> {
    let body = keenable_request(query, num_results, recency, chrono::Utc::now());

    let response = client
        .post(KEENABLE_SEARCH_URL)
        .header("Content-Type", "application/json")
        .header("X-API-Key", api_key)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Keenable request failed: {}", crate::error::error_chain(&e)))?;

    if !response.status().is_success() {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        return Err(format!("Keenable API error: {} {}", status, text));
    }

    let data: KeenableResponse = response
        .json()
        .await
        .map_err(|e| format!("Keenable JSON parse failed: {}", e))?;

    Ok(data
        .results
        .into_iter()
        .map(|r| (r.title, r.url, r.snippet))
        .collect())
}

/// Keenable request body. Recency becomes a `published_after` timestamp.
fn keenable_request(
    query: &str,
    num_results: u32,
    recency: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> Value {
    let mut body = json!({ "query": query, "max_results": num_results });
    if let Some(window) = recency.and_then(parse_recency_duration) {
        body["published_after"] =
            json!((now - window).to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    }
    body
}

// Same shape the SPA's executor sees: { query, results: [{position, title, url, snippet}, ...] }
fn format_results(query: &str, hits: Vec<Hit>, num_results: u32) -> Value {
    let results: Vec<Value> = hits
        .into_iter()
        .take(num_results as usize)
        .enumerate()
        .map(|(idx, (title, url, snippet))| {
            json!({
                "position": idx + 1,
                "title": title,
                "url": url,
                "snippet": snippet,
            })
        })
        .collect();
    json!({ "query": query, "results": results })
}

/// Same recency grammar as `parse_recency`, as a duration (month = 30 days,
/// year = 365 days) for providers that take a date instead of Google's `tbs`.
fn parse_recency_duration(recency: &str) -> Option<chrono::Duration> {
    let tbs = parse_recency(recency)?;
    let spec = tbs.strip_prefix("qdr:")?;
    let (unit, count) = spec.split_at(1);
    let count: i64 = if count.is_empty() {
        1
    } else {
        count.parse().ok()?
    };
    let hours = match unit {
        "h" => 1,
        "d" => 24,
        "w" => 24 * 7,
        "m" => 24 * 30,
        "y" => 24 * 365,
        _ => return None,
    };
    Some(chrono::Duration::hours(hours * count))
}

/// Parse recency like "3 days", "week", "2 hours" into Serper's `tbs` param.
/// Matches the SPA-side logic exactly.
fn parse_recency(recency: &str) -> Option<String> {
    let trimmed = recency.trim().to_lowercase();
    let unit_map = |u: &str| -> Option<&'static str> {
        match u {
            "hour" | "hours" => Some("h"),
            "day" | "days" => Some("d"),
            "week" | "weeks" => Some("w"),
            "month" | "months" => Some("m"),
            "year" | "years" => Some("y"),
            _ => None,
        }
    };

    // "<n> <unit>" pattern
    if let Some((num_str, unit_str)) = trimmed.split_once(char::is_whitespace) {
        if let (Ok(count), Some(u)) = (num_str.parse::<u32>(), unit_map(unit_str.trim())) {
            return Some(if count > 1 {
                format!("qdr:{}{}", u, count)
            } else {
                format!("qdr:{}", u)
            });
        }
    }
    // bare unit ("day", "week", ...)
    unit_map(&trimmed).map(|u| format!("qdr:{}", u))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_recency() {
        assert_eq!(parse_recency("hour").as_deref(), Some("qdr:h"));
        assert_eq!(parse_recency("3 days").as_deref(), Some("qdr:d3"));
        assert_eq!(parse_recency("1 week").as_deref(), Some("qdr:w"));
        assert_eq!(parse_recency("week").as_deref(), Some("qdr:w"));
        assert_eq!(parse_recency("garbage").as_deref(), None);
    }

    #[test]
    fn serper_stays_default_when_both_keys_are_set() {
        assert_eq!(
            pick_backend(Some("s"), Some("k")),
            Some(SearchBackend::Serper("s"))
        );
        assert_eq!(
            pick_backend(Some("  "), Some("k")),
            Some(SearchBackend::Keenable("k"))
        );
        assert_eq!(
            pick_backend(None, Some("k")),
            Some(SearchBackend::Keenable("k"))
        );
        assert_eq!(pick_backend(None, Some("")), None);
        assert_eq!(pick_backend(None, None), None);
    }

    #[test]
    fn keenable_request_maps_recency_to_published_after() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(
            keenable_request("rust news", 5, Some("3 days"), now),
            json!({"query": "rust news", "max_results": 5, "published_after": "2026-11-28T12:00:00Z"})
        );
        assert_eq!(
            keenable_request("q", 10, Some("hour"), now)["published_after"],
            json!("2026-12-01T11:00:00Z")
        );
        assert_eq!(
            keenable_request("q", 10, None, now),
            json!({"query": "q", "max_results": 10})
        );
        assert_eq!(
            keenable_request("q", 10, Some("garbage"), now),
            json!({"query": "q", "max_results": 10})
        );
    }

    #[test]
    fn keenable_results_use_the_serper_output_shape() {
        let data: KeenableResponse = serde_json::from_value(json!({
            "query": "q",
            "mode": "pro",
            "results": [
                {"title": "A", "url": "https://a.example", "snippet": "sa"},
                {"title": "B", "url": "https://b.example"}
            ]
        }))
        .unwrap();
        let hits = data
            .results
            .into_iter()
            .map(|r| (r.title, r.url, r.snippet))
            .collect();
        assert_eq!(
            format_results("q", hits, 1),
            json!({"query": "q", "results": [
                {"position": 1, "title": "A", "url": "https://a.example", "snippet": "sa"}
            ]})
        );
    }
}
