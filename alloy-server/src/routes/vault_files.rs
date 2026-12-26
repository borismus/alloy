//! `GET /api/vault/raw/{*path}`: a vault file as itself, for the file viewer
//! to show (images, PDFs, downloads) and run (web pages, in a frame).
//!
//! Everything served here may have been written by a coding agent
//! (`crate::workspace`), so every response is locked down: a sandbox policy
//! gives a page an origin of its own that can call nothing of Alloy's (and
//! `auth::refuse_foreign_origin` turns away what it tries), `nosniff` keeps a
//! note from being run as a script, links aren't followed, and `config.yaml`
//! isn't served. A page's `localStorage` is replaced by one Alloy keeps in the
//! vault: its data, saved beside it as `.<name>.storage.json`, is written into
//! the page here, and the page posts each change to the file viewer, which
//! saves it.

use std::path::Path;

use axum::{
    Router,
    extract::{Path as UrlPath, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
    routing::get,
};

use crate::{AppState, error::AppError, vault::Vault};

/// What a served file may do: run scripts and forms and open links, as an
/// origin of its own. Not `allow-same-origin`, which would hand it Alloy's.
pub const SANDBOX: &str = "sandbox allow-scripts allow-forms allow-popups allow-popups-to-escape-sandbox allow-modals allow-downloads";

/// The most page data kept, so a runaway page can't fill the vault.
pub const STORAGE_LIMIT: usize = 1024 * 1024;

pub fn router() -> Router<AppState> {
    Router::new().route("/api/vault/raw/{*path}", get(raw))
}

async fn raw(State(state): State<AppState>, UrlPath(path): UrlPath<String>) -> Result<Response, AppError> {
    serve(&state.vault, &path)
}

pub(crate) fn serve(vault: &Vault, path: &str) -> Result<Response, AppError> {
    let file = resolve_plain_file(vault, path)?;
    let bytes = std::fs::read(&file).map_err(|_| AppError::NotFound(format!("File not found: {path}")))?;
    let mime = mime_for(&file);
    let body = if mime.starts_with("text/html") {
        with_storage(&String::from_utf8_lossy(&bytes), &stored_data(&file)).into_bytes()
    } else {
        bytes
    };
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(SANDBOX));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    Ok(response)
}

/// `path` in the vault, refused if it isn't a plain file there: outside the
/// vault, through a link anywhere along the way, or `config.yaml`.
fn resolve_plain_file(vault: &Vault, path: &str) -> Result<std::path::PathBuf, AppError> {
    let resolved = vault.resolve(path)?;
    let root = vault.root().canonicalize().map_err(|e| AppError::Internal(e.to_string()))?;
    let relative = resolved.strip_prefix(vault.root()).map_err(|_| AppError::PathTraversal)?.to_path_buf();
    let not_found = || AppError::NotFound(format!("File not found: {path}"));
    let real = resolved.canonicalize().map_err(|_| not_found())?;
    // A link anywhere along the path makes the real path differ.
    if real != root.join(&relative) {
        return Err(AppError::PathTraversal);
    }
    if real == root.join("config.yaml") {
        return Err(AppError::NotFound(format!("File not found: {path}")));
    }
    if !real.is_file() {
        return Err(not_found());
    }
    Ok(real)
}

/// Where a page's data is kept: `.<name>.storage.json` beside it.
pub fn storage_path(page: &Path) -> std::path::PathBuf {
    let name = page.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    page.with_file_name(format!(".{name}.storage.json"))
}

/// The page's saved data, as a JSON object of strings, or `{}`.
fn stored_data(page: &Path) -> String {
    let path = storage_path(page);
    let ok = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && (m.len() as usize) <= STORAGE_LIMIT);
    let data = ok
        .then(|| std::fs::read_to_string(&path).ok())
        .flatten()
        .and_then(|text| serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&text).ok())
        .map(|map| map.into_iter().filter(|(_, v)| v.is_string()).collect::<serde_json::Map<_, _>>())
        .unwrap_or_default();
    serde_json::Value::Object(data).to_string()
}

/// `html` with a script first in it that gives the page Alloy's storage in
/// place of the browser's, which a sandboxed page can't use.
pub(crate) fn with_storage(html: &str, data: &str) -> String {
    // `<` can't end the script from inside a JSON string once escaped.
    let data = data.replace('<', "\\u003c");
    let script = format!(
        "<script>(()=>{{let d={data};const save=()=>{{try{{if(parent!==window)parent.postMessage({{alloyStorage:d}},'*')}}catch(e){{}}}};\
const store=(persist)=>{{let m=persist?null:{{}};const g=()=>persist?d:m;return{{getItem:k=>Object.prototype.hasOwnProperty.call(g(),k)?g()[k]:null,\
setItem:(k,v)=>{{g()[String(k)]=String(v);if(persist)save()}},removeItem:k=>{{delete g()[k];if(persist)save()}},\
clear:()=>{{if(persist){{d={{}};save()}}else m={{}}}},key:i=>Object.keys(g())[i]??null,get length(){{return Object.keys(g()).length}}}}}};\
for(const[n,p]of[['localStorage',true],['sessionStorage',false]]){{try{{Object.defineProperty(window,n,{{value:store(p),configurable:true}})}}catch(e){{}}}}}})();</script>"
    );
    let lower = html.to_ascii_lowercase();
    let at = find_tag_end(&lower, "<head")
        .or_else(|| find_tag_end(&lower, "<html"))
        .or_else(|| find_tag_end(&lower, "<!doctype"))
        .unwrap_or(0);
    format!("{}{script}{}", &html[..at], &html[at..])
}

/// Just past the first `<tag ...>` in `lower`.
fn find_tag_end(lower: &str, tag: &str) -> Option<usize> {
    let start = lower.find(tag)?;
    let next = lower[start + tag.len()..].chars().next()?;
    if !(next == '>' || next.is_whitespace()) {
        return None;
    }
    lower[start..].find('>').map(|end| start + end + 1)
}

fn mime_for(path: &Path) -> &'static str {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "md" | "markdown" => "text/markdown; charset=utf-8",
        "txt" | "log" | "yaml" | "yml" | "toml" | "py" | "rs" | "ts" | "tsx" | "sh" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "pdf" => "application/pdf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "woff2" => "font/woff2",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault() -> (tempfile::TempDir, Vault) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        std::fs::create_dir_all(root.join("outputs/task")).unwrap();
        std::fs::write(root.join("config.yaml"), "apiKey: SECRET").unwrap();
        std::fs::write(root.join("outputs/task/index.html"), "<!doctype html><html><head><title>t</title></head><body>hi</body></html>").unwrap();
        std::fs::write(root.join("outputs/task/notes.md"), "# notes").unwrap();
        std::fs::write(dir.path().join("outside.txt"), "outside").unwrap();
        let vault = Vault::new(root).unwrap();
        (dir, vault)
    }

    fn header(response: &Response, name: header::HeaderName) -> String {
        response.headers().get(name).map(|v| v.to_str().unwrap().to_string()).unwrap_or_default()
    }

    async fn body(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[tokio::test]
    async fn every_file_is_served_locked_down() {
        let (_dir, vault) = vault();
        for path in ["outputs/task/index.html", "outputs/task/notes.md"] {
            let response = serve(&vault, path).unwrap();
            let csp = header(&response, header::CONTENT_SECURITY_POLICY);
            assert!(csp.starts_with("sandbox ") && !csp.contains("allow-same-origin"), "{path}: {csp}");
            assert_eq!(header(&response, header::X_CONTENT_TYPE_OPTIONS), "nosniff");
        }
        let note = serve(&vault, "outputs/task/notes.md").unwrap();
        assert!(header(&note, header::CONTENT_TYPE).starts_with("text/markdown"));
        assert_eq!(body(note).await, "# notes");
    }

    #[tokio::test]
    async fn a_page_gets_its_saved_data_before_any_script_of_its_own() {
        let (_dir, vault) = vault();
        let data = r#"{"been":"[\"Lola\"]","evil":"</script><script>alert(1)</script>","n":3}"#;
        std::fs::write(vault.root().join("outputs/task/.index.html.storage.json"), data).unwrap();
        let page = body(serve(&vault, "outputs/task/index.html").unwrap()).await;
        let head = page.find("<head>").unwrap() + "<head>".len();
        assert!(page[head..].starts_with("<script>(()=>{let d={"), "{page}");
        assert!(page.contains(r#""been":"[\"Lola\"]""#), "{page}");
        // A value can't close the script, and only strings are kept.
        assert_eq!(page.matches("</script>").count(), 1, "{page}");
        assert!(!page.contains("\"n\":3"));
        assert!(page.ends_with("<title>t</title></head><body>hi</body></html>"));
    }

    #[test]
    fn the_storage_script_goes_after_the_doctype_when_there_is_no_head() {
        assert!(with_storage("<!DOCTYPE html><p>x", "{}").starts_with("<!DOCTYPE html><script>"));
        assert!(with_storage("<p>x</p>", "{}").starts_with("<script>"));
        assert!(with_storage("<html lang=en><body>", "{}").starts_with("<html lang=en><script>"));
        assert!(with_storage("<header>x</header>", "{}").starts_with("<script>"), "<header> isn't <head>");
    }

    #[test]
    fn config_yaml_links_and_paths_outside_the_vault_are_refused() {
        let (dir, vault) = vault();
        let task = vault.root().join("outputs/task");
        std::os::unix::fs::symlink(vault.root().join("config.yaml"), task.join("config-link")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("outside.txt"), task.join("outside-link")).unwrap();
        std::os::unix::fs::symlink(&task, vault.root().join("outputs/dir-link")).unwrap();
        for path in [
            "config.yaml",
            "/config.yaml",
            "outputs/task/config-link",
            "outputs/task/outside-link",
            "outputs/dir-link/notes.md",
            "../outside.txt",
            "outputs/../../outside.txt",
            "outputs/task",
            "outputs/task/missing.html",
        ] {
            assert!(serve(&vault, path).is_err(), "{path} was served");
        }
    }
}
