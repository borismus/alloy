//! Tokens for the GitHub App a workspace pushes as: an installation token
//! narrowed to one repository, valid for an hour. A fresh one is made for each
//! turn, so the VM never holds GitHub access between turns.

use std::path::Path;

use base64::Engine;
use serde_json::{json, Value};

use crate::config::GithubAppConfig;

const API: &str = "https://api.github.com";

/// A token that can push to and open pull requests in `repo` (`owner/name`)
/// only. What else it can do there is the App's permissions, and what it can't
/// do to the default branch is the repository's rules.
pub async fn repo_token(app: &GithubAppConfig, repo: &str) -> Result<String, String> {
    let (_, name) = repo.split_once('/').ok_or("a repository is named as owner/name")?;
    let jwt = app_jwt(app.app_id, &crate::workspace::expand_home(&app.private_key_path))?;
    let client = reqwest::Client::new();
    let get = |url: String| {
        client
            .get(url)
            .bearer_auth(&jwt)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "Alloy")
    };
    let response = get(format!("{API}/repos/{repo}/installation"))
        .send()
        .await
        .map_err(|e| format!("couldn't reach GitHub: {e}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        // The App's own page lets the user pick the account and repositories.
        let page = match get(format!("{API}/app")).send().await {
            Ok(r) if r.status().is_success() => r.json::<Value>().await.ok(),
            _ => None,
        }
        .and_then(|app| app["slug"].as_str().map(|slug| format!("https://github.com/apps/{slug}/installations/new")));
        let how = match page {
            Some(page) => format!("Add it at {page}"),
            None => "Add it in GitHub's settings, under Applications → Installed GitHub Apps → Configure".into(),
        };
        return Err(format!("The GitHub App isn't installed on {repo}. {how}, then reply here to try again."));
    }
    let installation: Value = checked(response).await?;
    let id = installation["id"].as_u64().ok_or("GitHub returned no installation id")?;
    let response = client
        .post(format!("{API}/app/installations/{id}/access_tokens"))
        .bearer_auth(&jwt)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "Alloy")
        .json(&json!({ "repositories": [name] }))
        .send()
        .await
        .map_err(|e| format!("couldn't reach GitHub: {e}"))?;
    let token: Value = checked(response).await?;
    let token = token["token"].as_str().ok_or("GitHub returned no token")?.to_string();

    // The agent must not be able to push to, force-push or delete the default
    // branch. GitHub enforces that with a ruleset; refuse to run where there
    // is none, rather than trust the agent.
    let with_token = |url: String| {
        client
            .get(url)
            .bearer_auth(&token)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "Alloy")
    };
    let info: Value = checked(with_token(format!("{API}/repos/{repo}")).send().await.map_err(|e| e.to_string())?).await?;
    let branch = info["default_branch"].as_str().ok_or("GitHub didn't name the default branch")?;
    let rules: Value = checked(
        with_token(format!("{API}/repos/{repo}/rules/branches/{branch}")).send().await.map_err(|e| e.to_string())?,
    )
    .await?;
    let missing = missing_rules(&rules);
    if !missing.is_empty() {
        return Err(format!(
            "{repo}'s default branch, {branch}, isn't protected enough for a VM thread to work in it. \
             At https://github.com/{repo}/settings/rules add a branch ruleset on the default branch, \
             set Active, with: {}. Add Repository admin to its bypass list, so you can still merge \
             and push yourself; the App isn't an admin and can't bypass it. Then reply here to try again.",
            missing.join(", ")
        ));
    }
    Ok(token)
}

/// How long the App's repositories are remembered: chats ask on every turn.
const REPOS_FRESH: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// The repositories the App is installed on (`owner/name`), most recently
/// pushed first: the ones a VM thread can work in. Remembered for a while, so
/// a chat's turn rarely waits on GitHub.
pub async fn reachable_repos(app: &GithubAppConfig) -> Result<Vec<String>, String> {
    use std::sync::{Mutex, OnceLock};
    type Cached = Option<(u64, std::time::Instant, Vec<String>)>;
    static CACHE: OnceLock<Mutex<Cached>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Some((id, at, repos)) = cache.lock().unwrap().as_ref() {
        if *id == app.app_id && at.elapsed() < REPOS_FRESH {
            return Ok(repos.clone());
        }
    }
    let jwt = app_jwt(app.app_id, &crate::workspace::expand_home(&app.private_key_path))?;
    let client = reqwest::Client::new();
    let request = |method: reqwest::Method, url: String, bearer: &str| {
        client
            .request(method, url)
            .bearer_auth(bearer)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "Alloy")
    };
    let send = |r: reqwest::RequestBuilder| async move { checked(r.send().await.map_err(|e| format!("couldn't reach GitHub: {e}"))?).await };
    let installations = send(request(reqwest::Method::GET, format!("{API}/app/installations"), &jwt)).await?;
    let mut found = Vec::new();
    for installation in installations.as_array().map(Vec::as_slice).unwrap_or_default() {
        let Some(id) = installation["id"].as_u64() else { continue };
        let token = send(request(reqwest::Method::POST, format!("{API}/app/installations/{id}/access_tokens"), &jwt)).await?;
        let token = token["token"].as_str().ok_or("GitHub returned no token")?.to_string();
        let listed = send(request(reqwest::Method::GET, format!("{API}/installation/repositories?per_page=100"), &token)).await?;
        found.extend(listed["repositories"].as_array().cloned().unwrap_or_default());
    }
    let repos = repo_names(&found);
    *cache.lock().unwrap() = Some((app.app_id, std::time::Instant::now(), repos.clone()));
    Ok(repos)
}

/// `owner/name` of each repository GitHub listed, most recently pushed first.
fn repo_names(repos: &[Value]) -> Vec<String> {
    let mut named: Vec<(&str, &str)> = repos
        .iter()
        .filter_map(|r| Some((r["full_name"].as_str()?, r["pushed_at"].as_str().unwrap_or(""))))
        .collect();
    // ISO 8601 times sort as text.
    named.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    named.into_iter().map(|(name, _)| name.to_string()).collect()
}

/// The rules a default branch needs before a workspace may push to its
/// repository, that `rules` (GitHub's active rules for the branch) lacks.
fn missing_rules(rules: &Value) -> Vec<&'static str> {
    let rules = rules.as_array().map(Vec::as_slice).unwrap_or_default();
    let has = |kind: &str| rules.iter().any(|rule| rule["type"] == kind);
    // A pull request with no approval needed is one the App could merge
    // itself, so it must ask for at least one. The App can't approve its own.
    let approvals = rules
        .iter()
        .filter(|rule| rule["type"] == "pull_request")
        .filter_map(|rule| rule["parameters"]["required_approving_review_count"].as_u64())
        .max()
        .unwrap_or(0);
    let mut missing = Vec::new();
    if approvals == 0 {
        missing.push("require a pull request before merging, with at least 1 required approval");
    }
    if !has("non_fast_forward") {
        missing.push("block force pushes");
    }
    if !has("deletion") {
        missing.push("restrict deletions");
    }
    missing
}

async fn checked(response: reqwest::Response) -> Result<Value, String> {
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        Ok(body)
    } else {
        Err(format!(
            "GitHub refused the App ({status}): {}",
            body["message"].as_str().unwrap_or("no message")
        ))
    }
}

/// The App's own short-lived JWT (RS256), signed with `openssl` so no crypto
/// crate is needed. Valid for nine minutes, backdated one for clock skew.
fn app_jwt(app_id: u64, key: &Path) -> Result<String, String> {
    let now = chrono::Utc::now().timestamp();
    let b64 = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let header = b64(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = b64(json!({ "iat": now - 60, "exp": now + 540, "iss": app_id.to_string() }).to_string().as_bytes());
    let signing_input = format!("{header}.{claims}");
    let signature = sign(signing_input.as_bytes(), key)?;
    Ok(format!("{signing_input}.{}", b64(&signature)))
}

fn sign(data: &[u8], key: &Path) -> Result<Vec<u8>, String> {
    use std::io::Write;
    if !key.exists() {
        return Err(format!("The GitHub App's private key isn't at {}.", key.display()));
    }
    let mut child = std::process::Command::new("openssl")
        .args(["dgst", "-sha256", "-binary", "-sign"])
        .arg(key)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("couldn't run openssl: {e}"))?;
    child.stdin.take().ok_or("openssl has no stdin")?.write_all(data).map_err(|e| e.to_string())?;
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "couldn't sign with the GitHub App's key: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn openssl(args: &[&str], input: Option<&[u8]>) -> std::process::Output {
        use std::io::Write;
        let mut child = std::process::Command::new("openssl")
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.unwrap_or_default()).unwrap();
        child.wait_with_output().unwrap()
    }

    #[test]
    fn the_app_jwt_is_signed_by_its_key_and_names_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("app.pem");
        let public = dir.path().join("app.pub");
        assert!(openssl(&["genrsa", "-out", key.to_str().unwrap(), "2048"], None).status.success());
        assert!(openssl(&["rsa", "-in", key.to_str().unwrap(), "-pubout", "-out", public.to_str().unwrap()], None)
            .status
            .success());

        let jwt = app_jwt(1234567, &key).unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let decode = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).unwrap();
        let claims: Value = serde_json::from_slice(&decode(parts[1])).unwrap();
        assert_eq!(claims["iss"], "1234567");
        assert!(claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap() <= 600, "GitHub's limit");

        let signature = dir.path().join("sig");
        std::fs::write(&signature, decode(parts[2])).unwrap();
        let verified = openssl(
            &["dgst", "-sha256", "-verify", public.to_str().unwrap(), "-signature", signature.to_str().unwrap()],
            Some(format!("{}.{}", parts[0], parts[1]).as_bytes()),
        );
        assert!(verified.status.success(), "{}", String::from_utf8_lossy(&verified.stdout));
    }

    #[test]
    fn a_default_branch_must_require_pull_requests_and_block_force_pushes_and_deletion() {
        let pr = |approvals: u64| json!({ "type": "pull_request", "parameters": { "required_approving_review_count": approvals } });
        let all = json!([{ "type": "deletion" }, { "type": "non_fast_forward" }, pr(1)]);
        assert!(missing_rules(&all).is_empty());
        assert_eq!(missing_rules(&json!([])).len(), 3, "an unprotected branch");
        let no_force_block = json!([{ "type": "deletion" }, pr(1)]);
        assert_eq!(missing_rules(&no_force_block), vec!["block force pushes"]);
        // With no approval required, the App could merge its own pull request.
        let no_approval = json!([{ "type": "deletion" }, { "type": "non_fast_forward" }, pr(0)]);
        assert_eq!(missing_rules(&no_approval), vec!["require a pull request before merging, with at least 1 required approval"]);
        // Two rulesets: one requiring an approval is enough.
        let two = json!([{ "type": "deletion" }, { "type": "non_fast_forward" }, pr(0), pr(2)]);
        assert!(missing_rules(&two).is_empty());
    }

    #[test]
    fn repositories_are_named_most_recently_pushed_first() {
        let repos = [
            json!({ "full_name": "me/old", "pushed_at": "2025-01-02T00:00:00Z" }),
            json!({ "full_name": "me/alloy", "pushed_at": "2026-12-27T04:00:00Z" }),
            json!({ "full_name": "me/never" }),
            json!({ "name": "no-full-name" }),
        ];
        assert_eq!(repo_names(&repos), ["me/alloy", "me/old", "me/never"]);
    }

    #[test]
    fn a_missing_key_is_named() {
        let err = app_jwt(1, Path::new("/nonexistent/app.pem")).unwrap_err();
        assert!(err.contains("/nonexistent/app.pem"), "{err}");
    }
}
