//! `search_directory` tool. Recursive substring search through allowed vault
//! directories. Ports [src/services/tools/builtin/search.ts](src/services/tools/builtin/search.ts)
//! literally — plain case-insensitive substring matching, no regex.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;
use serde_json::{Value, json};
use tokio::fs;

use crate::tools::{ToolContext, ToolRegistry, input_bool, input_string, input_usize};

const MAX_LIMIT: usize = 50;
const DEFAULT_LIMIT: usize = 20;
const MAX_FILE_SIZE: usize = 200 * 1024;
const MAX_RECURSION_DEPTH: usize = 6;
const MAX_CANDIDATES: usize = 200_000; // sanity bound on the (cheap) path/mtime walk
const SNIPPET_CONTEXT: usize = 60;
/// Located matches reported per file. Three is enough to aim a ranged
/// `read_file` at the right part of a long file without letting a term that
/// appears 400 times turn one search result into a wall of snippets.
const MAX_LOCATED_MATCHES: usize = 3;

const TEXT_EXTENSIONS: &[&str] = &["md", "txt", "yaml", "yml", "json", "js", "ts", "css", "html"];

/// One matching file in the result page: path + recency + a few located
/// snippets. The line numbers are the point: they are what `read_file`'s
/// `offset` takes, so a hit in a 16k-line conversation can be read around
/// instead of the file being pulled in from its (oldest) head.
#[derive(Serialize)]
struct FileMatch {
    path: String,
    modified: String,
    #[serde(skip)]
    mtime: SystemTime,
    #[serde(rename = "matchCount")]
    match_count: usize,
    /// Bounded to `MAX_LOCATED_MATCHES`: enough to aim a ranged read, few
    /// enough that search results don't grow into the cost ranged reads exist
    /// to avoid. Empty when only the filename matched.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    matches: Vec<MatchInfo>,
}

/// A single located content match.
#[derive(Serialize)]
struct MatchInfo {
    line: u32,
    snippet: String,
}

/// ISO-8601 (RFC 3339, seconds) UTC string for a file mtime.
fn iso(t: SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

pub async fn execute(
    registry: &ToolRegistry,
    ctx: &ToolContext,
    input: &Value,
) -> Result<String, String> {
    // The other file tools call it `path`, and some models (Gemini through
    // Antigravity) pass that here too, so it is accepted as another name.
    let given = |key| input_string(input, key).map(str::trim).filter(|s| !s.is_empty());
    let directory = match (given("directory"), given("path")) {
        (Some(directory), Some(path)) if directory != path => {
            return Err("Pass the directory to search once, as `directory`.".into())
        }
        (directory, path) => directory.or(path).unwrap_or(""),
    };
    let query = input_string(input, "query").unwrap_or("");
    if directory.is_empty() {
        return Err("Missing required parameter: directory".into());
    }
    if query.is_empty() {
        return Err("Missing required parameter: query".into());
    }

    // External mount: searchable per its audience. Resolution denies from config
    // alone when this caller may not read the mount, so an unauthorized search
    // never touches disk.
    let mount = crate::tools::mounts::is_mount_path(directory);

    if directory.contains("..") || directory.starts_with('/') {
        return Err("Invalid directory: must be relative and cannot contain \"..\"".into());
    }

    // The same directories `read_file` can read, so a model can find what it
    // is allowed to open.
    if !mount {
        if !crate::tools::files::is_readable_dir(directory) {
            return Err(format!(
                "Access denied: search not allowed for directory \"{}\"",
                directory
            ));
        }
    }

    let search_content = input_bool(input, "search_content").unwrap_or(true);
    // Fuzzy = match files containing ALL query terms anywhere (order-independent),
    // vs. the default exact contiguous substring.
    let fuzzy = input_bool(input, "fuzzy").unwrap_or(false);
    let limit = input_usize(input, "limit")
        .or_else(|| input_usize(input, "max_results")) // back-compat
        .unwrap_or(DEFAULT_LIMIT)
        .clamp(1, MAX_LIMIT);
    let offset = input_usize(input, "offset").unwrap_or(0);
    let file_ext = input_string(input, "file_extension").map(|s| s.to_string());
    let sort = match input_string(input, "sort").map(str::trim).unwrap_or("recent") {
        "" | "recent" => SearchSort::Recent,
        "oldest" => SearchSort::Oldest,
        "matches" => SearchSort::Matches,
        other => {
            return Err(format!(
                "Invalid sort \"{other}\": use \"recent\", \"oldest\", or \"matches\""
            ));
        }
    };
    let range = crate::tools::modified::ModifiedRange::from_input(input)?;

    // Mount roots resolve to an external absolute path; vault searches go
    // through the sandbox. Either way the label stays the request path so
    // result `path` fields read as `private/<alias>/…`, `shared/<alias>/…`, or
    // `notes/…` — never the host path.
    let search_path = if mount {
        match crate::tools::mounts::resolve_for(
            &registry.config,
            registry.vault.root(),
            directory,
            ctx.model_is_local,
        ) {
            Ok(Some(abs)) => abs,
            _ => return Err(format!("Directory not found: {}", directory)),
        }
    } else {
        registry.vault.resolve(directory).map_err(|e| e.to_string())?
    };
    if fs::metadata(&search_path).await.is_err() {
        return Err(format!("Directory not found: {}", directory));
    }
    let excludes = if mount {
        if crate::tools::mounts::is_private_path(directory) {
            ctx.mark_private_read();
        }
        crate::tools::mounts::exclude_roots(&registry.config, registry.vault.root(), directory)
    } else if !ctx.model_is_local {
        // Snippets are content, so a search is a read in miniature: conversations
        // and notes carrying private material have to drop out of the candidate
        // set before anything is scanned.
        crate::tools::conversation_privacy::hidden_for_cloud(registry.vault.root(), &search_path)
            .await
    } else {
        Vec::new()
    };

    // Phase 1: gather candidate text files (path + mtime only — no content
    // reads) within the date range, most recent first.
    let mut candidates =
        collect_candidates(&search_path, directory, file_ext.as_deref(), &excludes).await;
    candidates.retain(|c| range.contains(c.2));
    candidates.sort_by(|a, b| b.2.cmp(&a.2));

    // Phase 2: scan every candidate. The full set of matches gives the total
    // and the date range, so a caller shown only the newest page knows when
    // older material exists (a grep over these notes is sub-second).
    let query_lower = query.to_lowercase();
    let terms: Vec<String> = if fuzzy {
        query_lower.split_whitespace().map(str::to_string).collect()
    } else {
        Vec::new()
    };
    let mut matched: Vec<FileMatch> = Vec::new();
    for (abs, rel, mtime) in candidates {
        let filename_lower = Path::new(&rel)
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();

        // Read content once (unless disabled or oversized).
        let content = if search_content {
            let size_ok = fs::metadata(&abs)
                .await
                .map(|m| (m.len() as usize) <= MAX_FILE_SIZE)
                .unwrap_or(false);
            if size_ok {
                fs::read_to_string(&abs).await.ok()
            } else {
                None
            }
        } else {
            None
        };

        let hit = if fuzzy {
            match content.as_deref() {
                Some(c) => fuzzy_match(c, &filename_lower, &terms),
                None if terms.iter().all(|t| filename_lower.contains(t)) => {
                    Some((terms.len(), Vec::new()))
                }
                None => None,
            }
        } else {
            let fname = filename_lower.contains(&query_lower);
            let (count, located) = match content.as_deref() {
                Some(c) => {
                    let ms = find_matches(c, &query_lower);
                    (ms.len(), take_located(ms))
                }
                None => (0, Vec::new()),
            };
            if fname || count > 0 {
                Some((count.max(usize::from(fname)), located))
            } else {
                None
            }
        };

        if let Some((count, matches)) = hit {
            matched.push(FileMatch {
                path: rel,
                modified: iso(mtime),
                mtime,
                match_count: count,
                matches,
            });
        }
    }

    // Candidates were scanned newest first, so `matched` is already in
    // `recent` order; the other orders are stable re-sorts of it.
    match sort {
        SearchSort::Recent => {}
        SearchSort::Oldest => matched.sort_by(|a, b| a.mtime.cmp(&b.mtime)),
        SearchSort::Matches => matched.sort_by(|a, b| b.match_count.cmp(&a.match_count)),
    }

    let total_matched = matched.len();
    let oldest = matched.iter().map(|m| m.mtime).min();
    let newest = matched.iter().map(|m| m.mtime).max();
    let page: Vec<&FileMatch> = matched.iter().skip(offset).take(limit).collect();
    let returned = page.len();
    let mut obj = json!({
        "directory": directory,
        "query": query,
        "totalMatches": total_matched,
        "offset": offset,
        "returned": returned,
        "files": page,
    });
    if let (Some(oldest), Some(newest)) = (oldest, newest) {
        obj["oldestModified"] = json!(crate::tools::modified::date(oldest));
        obj["newestModified"] = json!(crate::tools::modified::date(newest));
    }
    if offset + returned < total_matched {
        obj["nextOffset"] = json!(offset + returned);
    }
    Ok(serde_json::to_string_pretty(&obj).unwrap_or_default())
}

#[derive(Clone, Copy)]
enum SearchSort {
    /// Newest modified first (the default).
    Recent,
    /// Oldest modified first.
    Oldest,
    /// Most matches first; ties newest first.
    Matches,
}

/// Walk `root` (bounded by depth and MAX_CANDIDATES), collecting text files as
/// `(abs_path, request-relative-path, mtime)`. Cheap: no content is read here.
/// Skips dotfiles and anything under `excludes`.
async fn collect_candidates(
    root: &Path,
    label: &str,
    file_ext: Option<&str>,
    excludes: &[PathBuf],
) -> Vec<(PathBuf, String, SystemTime)> {
    let mut out: Vec<(PathBuf, String, SystemTime)> = Vec::new();
    let mut stack: Vec<(PathBuf, String, usize)> = vec![(root.to_path_buf(), label.to_string(), 0)];

    while let Some((full, rel, depth)) = stack.pop() {
        if out.len() >= MAX_CANDIDATES {
            break;
        }
        let mut entries = match fs::read_dir(&full).await {
            Ok(e) => e,
            Err(_) => continue,
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            if out.len() >= MAX_CANDIDATES {
                break;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let entry_full = entry.path();
            if excludes.iter().any(|ex| entry_full.starts_with(ex)) {
                continue;
            }
            let file_type = match entry.file_type().await {
                Ok(t) => t,
                Err(_) => continue,
            };
            let entry_rel = if rel.ends_with('/') {
                format!("{}{}", rel, name)
            } else {
                format!("{}/{}", rel, name)
            };
            if file_type.is_dir() {
                if depth < MAX_RECURSION_DEPTH {
                    stack.push((entry_full, entry_rel, depth + 1));
                }
                continue;
            }
            if let Some(ext) = file_ext {
                if !name.ends_with(&format!(".{}", ext)) {
                    continue;
                }
            }
            if !is_text_file(&name) {
                continue;
            }
            let mtime = entry
                .metadata()
                .await
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            out.push((entry_full, entry_rel, mtime));
        }
    }
    out
}

fn is_text_file(name: &str) -> bool {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_lowercase());
    matches!(ext.as_deref(), Some(e) if TEXT_EXTENSIONS.contains(&e))
}

fn find_matches(content: &str, query_lower: &str) -> Vec<MatchInfo> {
    let mut out = Vec::new();
    for (i, line) in content.lines().enumerate() {
        let lower = line.to_lowercase();
        if let Some(idx) = lower.find(query_lower) {
            out.push(MatchInfo {
                line: (i + 1) as u32,
                snippet: snippet_around(line, idx, query_lower.len()),
            });
        }
    }
    out
}

/// Keep the first N located matches, dropping the rest. The total count is
/// reported separately, so "7 matches, here are the first 3 lines" stays
/// honest.
fn take_located(mut matches: Vec<MatchInfo>) -> Vec<MatchInfo> {
    matches.truncate(MAX_LOCATED_MATCHES);
    matches
}

/// Extract a `...context needle context...` snippet around a match at byte `idx`
/// (of length `match_len`) within `line`, snapped to char boundaries.
pub(crate) fn snippet_around(line: &str, idx: usize, match_len: usize) -> String {
    let start = idx.saturating_sub(SNIPPET_CONTEXT);
    let end = (idx + match_len + SNIPPET_CONTEXT).min(line.len());
    let s = nearest_char_boundary(line, start, false);
    let e = nearest_char_boundary(line, end, true);
    let mut snippet = line[s..e].to_string();
    if s > 0 {
        snippet = format!("...{}", snippet);
    }
    if e < line.len() {
        snippet = format!("{}...", snippet);
    }
    snippet
}

/// Fuzzy (multi-term) match: succeeds when EVERY term appears somewhere in the
/// content or filename (order-independent, not necessarily adjacent). Returns
/// (count of lines containing any term, first located matches) or None.
fn fuzzy_match(
    content: &str,
    filename_lower: &str,
    terms: &[String],
) -> Option<(usize, Vec<MatchInfo>)> {
    if terms.is_empty() {
        return None;
    }
    let content_lower = content.to_lowercase();
    if !terms
        .iter()
        .all(|t| content_lower.contains(t) || filename_lower.contains(t))
    {
        return None;
    }
    let mut count = 0usize;
    let mut located: Vec<MatchInfo> = Vec::new();
    for (i, line) in content.lines().enumerate() {
        let ll = line.to_lowercase();
        if let Some((idx, len)) = terms
            .iter()
            .filter_map(|t| ll.find(t).map(|i| (i, t.len())))
            .min_by_key(|(i, _)| *i)
        {
            count += 1;
            if located.len() < MAX_LOCATED_MATCHES {
                located.push(MatchInfo {
                    line: (i + 1) as u32,
                    snippet: snippet_around(line, idx, len),
                });
            }
        }
    }
    Some((count.max(1), located))
}

/// Snap a byte offset to a char boundary in `s`. `forward=true` moves
/// right; `false` moves left. Keeps `find_matches` panic-free on multi-byte
/// content.
pub(crate) fn nearest_char_boundary(s: &str, mut idx: usize, forward: bool) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    while idx > 0 && !s.is_char_boundary(idx) {
        if forward {
            idx += 1;
        } else {
            idx -= 1;
        }
    }
    idx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_substring_match() {
        let m = find_matches("Hello world\nfoo bar Hello\n", "hello");
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].line, 1);
        assert!(m[0].snippet.contains("Hello"));
        assert_eq!(m[1].line, 2);
    }

    #[test]
    fn snippet_truncation_with_ellipsis() {
        let long_line: String = "a".repeat(200) + "needle" + &"b".repeat(200);
        let m = find_matches(&long_line, "needle");
        assert_eq!(m.len(), 1);
        assert!(m[0].snippet.starts_with("..."));
        assert!(m[0].snippet.ends_with("..."));
        assert!(m[0].snippet.contains("needle"));
    }

    /// Search allows exactly the directories `read_file` can read. It once kept
    /// its own list without `tasks/`, so a model looking for a task by name
    /// was denied and fell back to opening task files one by one.
    #[tokio::test]
    async fn searches_every_directory_read_file_can_read() {
        let vault = TempDir::new("vault-dirs");
        let external = TempDir::new("ext-dirs");
        std::fs::create_dir_all(vault.0.join("tasks")).unwrap();
        std::fs::write(
            vault.0.join("tasks/daily.yaml"),
            "title: Local daily briefing\n",
        )
        .unwrap();
        std::fs::write(vault.0.join("config.yaml"), "apiKey: daily-secret\n").unwrap();
        let reg = registry_with_private(&vault.0, &external.0);

        let out = execute(&reg, &ctx(true), &json!({ "directory": "tasks", "query": "daily" }))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["returned"], 1, "{out}");
        assert!(out.contains("tasks/daily.yaml"), "{out}");

        // The vault root (config.yaml) stays out of reach.
        for root in [".", "", "/", "config.yaml"] {
            let denied = execute(&reg, &ctx(true), &json!({ "directory": root, "query": "daily" })).await;
            assert!(denied.is_err(), "{root:?} must be denied: {denied:?}");
        }
    }

    /// Gemini through Antigravity calls this tool with `path`, the name the
    /// other file tools use. Every such call used to fail with "Missing
    /// required parameter: directory".
    #[tokio::test]
    async fn accepts_path_as_another_name_for_directory() {
        let vault = TempDir::new("vault-path");
        let external = TempDir::new("ext-path");
        std::fs::create_dir_all(vault.0.join("tasks")).unwrap();
        std::fs::write(vault.0.join("tasks/daily.yaml"), "title: Local daily briefing\n").unwrap();
        std::fs::write(vault.0.join("config.yaml"), "apiKey: daily-secret\n").unwrap();
        let reg = registry_with_private(&vault.0, &external.0);

        let out = execute(&reg, &ctx(true), &json!({ "path": "tasks", "query": "daily" })).await.unwrap();
        assert!(out.contains("tasks/daily.yaml"), "{out}");
        let same = execute(&reg, &ctx(true), &json!({ "directory": "tasks", "path": "tasks", "query": "daily" })).await;
        assert!(same.is_ok(), "{same:?}");

        // The vault root stays out of reach under either name.
        for root in [".", "/", "config.yaml"] {
            let denied = execute(&reg, &ctx(true), &json!({ "path": root, "query": "daily" })).await;
            assert!(denied.is_err(), "{root:?} must be denied: {denied:?}");
        }
        // Two different directories are refused rather than one picked: a
        // record's reader looks at `path` first, and must see what was searched.
        let both = execute(&reg, &ctx(true), &json!({ "directory": "tasks", "path": "notes", "query": "daily" })).await;
        assert!(both.is_err(), "{both:?}");
    }

    #[tokio::test]
    async fn fuzzy_matches_nonadjacent_terms() {
        let vault = TempDir::new("vault-fz");
        let external = TempDir::new("ext-fz");
        std::fs::write(
            external.0.join("note.md"),
            "Water consumption is high in modern data centers.",
        )
        .unwrap();
        let reg = registry_with_private(&vault.0, &external.0);
        let dir = "private/notes";

        // Exact (default): "data center water" is not a contiguous substring → no hit.
        let exact = execute(&reg, &ctx(true), &json!({ "directory": dir, "query": "data center water" }))
            .await
            .unwrap();
        let ev: serde_json::Value = serde_json::from_str(&exact).unwrap();
        assert_eq!(ev["returned"], 0);

        // Fuzzy: all three terms present anywhere → one hit.
        let fz = execute(
            &reg,
            &ctx(true),
            &json!({ "directory": dir, "query": "data center water", "fuzzy": true }),
        )
        .await
        .unwrap();
        let fv: serde_json::Value = serde_json::from_str(&fz).unwrap();
        assert_eq!(fv["returned"], 1);
        assert!(fz.contains("note.md"));
    }

    /// The line numbers are the whole point of the change: without them a
    /// caller knows a 16k-line conversation matched but not where, and has to
    /// read it from its (oldest) head.
    #[tokio::test]
    async fn located_matches_carry_line_numbers_and_stay_bounded() {
        let vault = TempDir::new("vault-loc");
        let external = TempDir::new("ext-loc");
        let mut body = String::new();
        for i in 1..=50 {
            // Needle on lines 3, 8, 13, ... — ten hits in total.
            if i % 5 == 3 {
                body.push_str("a sneaky needle here\n");
            } else {
                body.push_str("filler\n");
            }
        }
        std::fs::write(external.0.join("note.md"), &body).unwrap();
        let reg = registry_with_private(&vault.0, &external.0);

        let out = execute(
            &reg,
            &ctx(true),
            &json!({ "directory": "private/notes", "query": "needle" }),
        )
        .await
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let file = &v["files"][0];

        // The total stays honest even though the located set is trimmed.
        assert_eq!(file["matchCount"], 10);
        let matches = file["matches"].as_array().unwrap();
        assert_eq!(matches.len(), MAX_LOCATED_MATCHES);
        assert_eq!(matches[0]["line"], 3);
        assert_eq!(matches[1]["line"], 8);
        assert_eq!(matches[2]["line"], 13);
        assert!(matches[0]["snippet"].as_str().unwrap().contains("needle"));
    }

    /// Fuzzy hits have to be aimable too, and a filename-only hit has nowhere
    /// to point — it must omit the field rather than invent line 1.
    #[tokio::test]
    async fn fuzzy_matches_are_located_and_name_only_hits_are_not() {
        let vault = TempDir::new("vault-loc2");
        let external = TempDir::new("ext-loc2");
        std::fs::write(
            external.0.join("water.md"),
            "intro\nmore intro\nWater use in data centers\n",
        )
        .unwrap();
        let reg = registry_with_private(&vault.0, &external.0);

        let fz = execute(
            &reg,
            &ctx(true),
            &json!({ "directory": "private/notes", "query": "data water", "fuzzy": true }),
        )
        .await
        .unwrap();
        let fv: serde_json::Value = serde_json::from_str(&fz).unwrap();
        assert_eq!(fv["files"][0]["matches"][0]["line"], 3);

        // Name-only match: content is not searched, so there is no line to give.
        let name_only = execute(
            &reg,
            &ctx(true),
            &json!({ "directory": "private/notes", "query": "water", "search_content": false }),
        )
        .await
        .unwrap();
        let nv: serde_json::Value = serde_json::from_str(&name_only).unwrap();
        assert_eq!(nv["returned"], 1);
        assert!(nv["files"][0].get("matches").is_none());
    }

    #[test]
    fn text_file_detection() {
        assert!(is_text_file("foo.md"));
        assert!(is_text_file("data.YAML"));
        assert!(!is_text_file("image.png"));
        assert!(!is_text_file("noext"));
    }

    // ---- private-mount search enforcement (local-only) ----
    use serde_json::json;
    use std::sync::Arc;

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            // The clock alone isn't unique: on macOS it counts microseconds,
            // and tests running side by side made the same folder, then one
            // deleted it under the other.
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let mut p = std::env::temp_dir();
            p.push(format!(
                "alloy-search-test-{}-{}-{}-{}",
                tag,
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&p).unwrap();
            TempDir(p.canonicalize().unwrap())
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Write `name` with `body`, last modified on `date` (YYYY-MM-DD, UTC).
    fn write_dated(dir: &std::path::Path, name: &str, body: &str, date: &str) {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, body).unwrap();
        let t = crate::tools::modified::parse_date_bound(date).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(t).unwrap();
    }

    /// Four notes on one topic spanning two decades, plus one off-topic.
    fn dated_notes() -> (TempDir, TempDir, Arc<ToolRegistry>) {
        let vault = TempDir::new("vault-dated");
        let external = TempDir::new("ext-dated");
        write_dated(&external.0, "2006 pace.md", "pace layers once", "2006-03-14");
        write_dated(&external.0, "old/2012 pace.md", "pace layers\npace layers\npace layers", "2012-07-01");
        write_dated(&external.0, "2019 pace.md", "pace layers\npace layers", "2019-05-05");
        write_dated(&external.0, "2026 pace.md", "pace layers once more", "2026-10-01");
        write_dated(&external.0, "2026 other.md", "nothing relevant", "2026-10-02");
        let reg = registry_with_private(&vault.0, &external.0);
        (vault, external, reg)
    }

    async fn search(reg: &ToolRegistry, extra: Value) -> Value {
        let mut input = json!({ "directory": "private/notes", "query": "pace layers" });
        for (k, v) in extra.as_object().unwrap() {
            input[k] = v.clone();
        }
        serde_json::from_str(&execute(reg, &ctx(true), &input).await.unwrap()).unwrap()
    }

    fn paths(v: &Value) -> Vec<String> {
        v["files"].as_array().unwrap().iter()
            .map(|f| f["path"].as_str().unwrap().trim_start_matches("private/notes/").to_string())
            .collect()
    }

    /// Old notes were only reachable by paging: a page of the newest matches
    /// came back with no sign that older ones existed.
    #[tokio::test]
    async fn search_reports_every_match_even_when_the_page_is_short() {
        let (_v, _e, reg) = dated_notes();
        let v = search(&reg, json!({ "limit": 1 })).await;
        assert_eq!(paths(&v), ["2026 pace.md"]);
        assert_eq!(v["totalMatches"], 4);
        assert_eq!(v["oldestModified"], "2006-03-14");
        assert_eq!(v["newestModified"], "2026-10-01");
        assert_eq!(v["nextOffset"], 1);
    }

    #[tokio::test]
    async fn search_sorts_by_recent_oldest_or_matches() {
        let (_v, _e, reg) = dated_notes();
        assert_eq!(
            paths(&search(&reg, json!({})).await),
            ["2026 pace.md", "2019 pace.md", "old/2012 pace.md", "2006 pace.md"]
        );
        assert_eq!(
            paths(&search(&reg, json!({ "sort": "oldest" })).await),
            ["2006 pace.md", "old/2012 pace.md", "2019 pace.md", "2026 pace.md"]
        );
        // Most matches first; ties newest first.
        assert_eq!(
            paths(&search(&reg, json!({ "sort": "matches" })).await),
            ["old/2012 pace.md", "2019 pace.md", "2026 pace.md", "2006 pace.md"]
        );
    }

    #[tokio::test]
    async fn search_filters_by_modified_date() {
        let (_v, _e, reg) = dated_notes();
        let before = search(&reg, json!({ "modified_before": "2015" })).await;
        assert_eq!(paths(&before), ["old/2012 pace.md", "2006 pace.md"]);
        assert_eq!(before["totalMatches"], 2);
        assert_eq!(before["newestModified"], "2012-07-01");

        let between = search(&reg, json!({ "modified_after": "2012-07", "modified_before": "2019-05-05" })).await;
        assert_eq!(paths(&between), ["old/2012 pace.md"]);

        let none = search(&reg, json!({ "modified_after": "2027" })).await;
        assert_eq!(none["totalMatches"], 0);
        assert!(none.get("oldestModified").is_none());
    }

    #[tokio::test]
    async fn search_rejects_an_unknown_sort_or_date() {
        let (_v, _e, reg) = dated_notes();
        for bad in [json!({ "sort": "relevance" }), json!({ "modified_before": "last year" })] {
            let mut input = json!({ "directory": "private/notes", "query": "pace layers" });
            for (k, v) in bad.as_object().unwrap() {
                input[k] = v.clone();
            }
            assert!(execute(&reg, &ctx(true), &input).await.is_err(), "{bad}");
        }
    }

    fn registry_with_private(
        vault_dir: &std::path::Path,
        external_dir: &std::path::Path,
    ) -> Arc<ToolRegistry> {
        use crate::config::{Config, PrivateDir};
        use crate::providers::ProviderRegistry;
        use crate::skill_registry::SkillRegistry;
        use crate::vault::Vault;

        let config = Config {
            private_read_only_dirs: vec![PrivateDir {
                alias: "notes".into(),
                path: external_dir.to_path_buf(),
                exclude_dirs: Vec::new(),
                description: None,
                audience: crate::config::Audience::Local,
            }],
            ..Config::default()
        };
        Arc::new(ToolRegistry::new(
            Arc::new(config),
            Arc::new(Vault::new(vault_dir.to_path_buf()).unwrap()),
            ProviderRegistry::from_configs(&[]),
            Arc::new(SkillRegistry::new()),
        ))
    }

    fn ctx(model_is_local: bool) -> ToolContext {
        ToolContext {
            message_id: None,
            conversation_id: None,
            thread: None,
            model_is_local,
            execution_policy: crate::execution_policy::ExecutionPolicy::interactive(),
            memory_read_this_turn: Default::default(),
            private_read_this_turn: Default::default(),
        }
    }

    /// `~/Notes` local-only with a shared `Public/` subfolder.
    fn registry_with_nested_mounts(
        vault_dir: &std::path::Path,
        notes_root: &std::path::Path,
    ) -> Arc<ToolRegistry> {
        use crate::config::{Audience, Config, PrivateDir};
        use crate::providers::ProviderRegistry;
        use crate::skill_registry::SkillRegistry;
        use crate::vault::Vault;

        let config = Config {
            private_read_only_dirs: vec![
                PrivateDir {
                    alias: "obsidian_vault".into(),
                    path: notes_root.to_path_buf(),
                    exclude_dirs: Vec::new(),
                    description: None,
                    audience: Audience::Local,
                },
                PrivateDir {
                    alias: "public".into(),
                    path: notes_root.join("Public"),
                    exclude_dirs: Vec::new(),
                    description: None,
                    audience: Audience::All,
                },
            ],
            ..Config::default()
        };
        Arc::new(ToolRegistry::new(
            Arc::new(config),
            Arc::new(Vault::new(vault_dir.to_path_buf()).unwrap()),
            ProviderRegistry::from_configs(&[]),
            Arc::new(SkillRegistry::new()),
        ))
    }

    /// Search is the risky surface: it pulls content in without the model
    /// naming a file, so the audience boundary has to hold per-directory.
    #[tokio::test]
    async fn cloud_search_covers_the_shared_mount_only() {
        let vault = TempDir::new("vault-search-nest");
        let notes = TempDir::new("notes-search-nest");
        std::fs::create_dir_all(notes.0.join("Public")).unwrap();
        std::fs::write(notes.0.join("Journal.md"), "the needle is private").unwrap();
        std::fs::write(notes.0.join("Public/Essay.md"), "the needle is published").unwrap();
        let reg = registry_with_nested_mounts(&vault.0, &notes.0);

        let found = execute(
            &reg,
            &ctx(false),
            &json!({ "directory": "shared/public", "query": "needle" }),
        )
        .await
        .unwrap();
        assert!(found.contains("shared/public/Essay.md"), "{found}");
        assert!(!found.contains("Journal"), "private sibling leaked: {found}");
        assert!(!found.contains("is private"), "private content leaked: {found}");

        // The private parent is not searchable by a cloud model at all.
        let err = execute(
            &reg,
            &ctx(false),
            &json!({ "directory": "private/obsidian_vault", "query": "needle" }),
        )
        .await
        .unwrap_err();
        assert!(err.starts_with("Directory not found"), "{err}");

        // A local model searching the parent sees its own files, but the nested
        // mount stays carved out so results keep one address per file.
        let local = execute(
            &reg,
            &ctx(true),
            &json!({ "directory": "private/obsidian_vault", "query": "needle" }),
        )
        .await
        .unwrap();
        assert!(local.contains("Journal.md"), "{local}");
        assert!(!local.contains("Essay.md"), "nested mount leaked into parent search: {local}");
    }

    #[tokio::test]
    async fn private_search_local_finds_cloud_denied() {
        let vault = TempDir::new("vault");
        let external = TempDir::new("ext");
        std::fs::write(external.0.join("note.md"), "the needle is here").unwrap();
        let reg = registry_with_private(&vault.0, &external.0);
        let input = json!({ "directory": "private/notes", "query": "needle" });

        // Local model finds the match; result path stays under the mount.
        let ok = execute(&reg, &ctx(true), &input).await.unwrap();
        assert!(ok.contains("needle"));
        assert!(ok.contains("private/notes/note.md"));
        assert!(!ok.contains(external.0.to_str().unwrap()));

        // Cloud model is denied and learns nothing.
        let err = execute(&reg, &ctx(false), &input).await.unwrap_err();
        assert!(!err.contains("needle"));
        assert!(!err.contains("note.md"));
    }
}
