//! Workspace threads: a coding agent (Claude Code for now) in a VM of its own.
//!
//! A workspace is a background thread (`crate::threads`) whose turns run in a
//! VM instead of on this machine. The VM sees the task's own folders, `/work`
//! (its workbench), `/out` (its results, in the vault under `outputs/`) and
//! the agent's session store, and nothing else of the user's: not their home
//! folder, the rest of the vault, a checkout, or their credentials. Its secrets come
//! per turn, through files the VM launcher reads, never a command line: the
//! Claude token, and when the workspace has a repository, a GitHub App token for
//! that repository alone that expires within the hour. Without a VM a
//! workspace doesn't run at all.
//!
//! Alloy knows nothing of git: the agent clones, branches, pushes and opens
//! its pull request with `git` and `gh`, and GitHub enforces what the App may
//! do (push branches, open pull requests) and what the repository's rules
//! forbid (pushing to, force-pushing or merging into the default branch).
//!
//! Each conversation is marked by a `workspace:` block in its header. Every
//! turn, the first and each reply, resumes the same agent session, in a VM
//! made fresh from the image and deleted when the turn ends, so only the
//! task's folders take up disk between turns. Each turn is limited to
//! [`TURN_LIMIT`], inside the GitHub token's hour.

pub mod github;
pub mod sandbox;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use crate::config::{CliAdapter, Config, ProviderKind};
use crate::providers::{ChatMessage, Provider, ProviderArc, StreamRequest, StreamResult};
use crate::tools::{input_string, ToolContext, ToolRegistry};
use crate::vault::Vault;

pub use sandbox::Sandbox;

/// The longest one workspace turn runs. Under the GitHub token's hour, so a
/// push at the end of a long turn still works.
pub const TURN_LIMIT: Duration = Duration::from_secs(55 * 60);
/// A workspace thread's first turn, as `crate::threads` supervises it: past
/// [`TURN_LIMIT`], which ends the turn itself.
pub const THREAD_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// What a conversation's header says about its workspace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceHeader {
    /// The agent that runs in it. Only `claude` so far.
    pub agent: String,
    /// The GitHub repository (`owner/name`) it may push to, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

/// The tool that starts a VM thread.
pub const TOOL: &str = "spawn_vm_thread";

/// Whether a recorded tool call started a VM thread: under its name, through
/// MCP (`mcp__alloy__spawn_vm_thread`), or as `delegate_coding`, its name in
/// conversations from before 0.6.
pub fn is_tool(name: &str) -> bool {
    [TOOL, "delegate_coding"].iter().any(|t| name == *t || name.ends_with(&format!("__{t}")))
}

/// What a tool result says when a workspace waits for the user's approval.
pub fn proposal_result(model: &str) -> String {
    format!("Proposed a VM thread on {model}.")
}

/// The model a workspace proposal's result names, as worded now or before 0.6.
pub fn proposed_model(result: &str) -> Option<String> {
    let rest = result
        .strip_prefix("Proposed a VM thread on ")
        .or_else(|| result.strip_prefix("Proposed a coding task on "))?;
    let model = rest.split_once(". ").map_or(rest.trim_end_matches('.'), |(m, _)| m);
    (!model.is_empty()).then(|| model.to_string())
}

/// `owner/name`, with GitHub's characters only.
pub fn valid_repo(repo: &str) -> bool {
    let ok = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    matches!(repo.split_once('/'), Some((owner, name)) if ok(owner) && ok(name))
}

/// The VM's name. Conversation ids are digits, letters and dashes.
pub fn container_name(conversation_id: &str) -> String {
    format!("alloy-ws-{conversation_id}")
}

pub(crate) fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest),
        None => PathBuf::from(path),
    }
}

/// Where a workspace keeps its state: `work/` (the VM's `/work`), `claude/`
/// (the agent's session store, its `~/.claude`), and the session id beside
/// them, out of the VM's reach.
fn state_dir(config: &Config, conversation_id: &str) -> PathBuf {
    workspaces_root(config).join(conversation_id)
}

fn workspaces_root(config: &Config) -> PathBuf {
    config
        .workspaces
        .as_ref()
        .and_then(|w| w.root.as_deref())
        .map(expand_home)
        .unwrap_or_else(|| expand_home("~/Library/Application Support/Alloy/workspaces"))
}

/// How long a thread's workbench and session are kept after its last turn.
/// Its results, in the vault, are the user's to keep or delete.
pub const WORKBENCH_KEPT: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// How long a thread's build output and download caches are kept after its
/// last turn. They are what fills a disk (a Rust build is a couple of
/// gigabytes) and can all be made again; its code, the tools it installed and
/// its session stay until [`WORKBENCH_KEPT`].
pub const BUILD_OUTPUT_KEPT: Duration = Duration::from_secs(3 * 24 * 60 * 60);

/// Download caches, by their place under /work (see the image's environment
/// in `sandbox`).
const CACHES: [&str; 3] = [".cache", ".cargo/registry", ".cargo/git"];

/// The least free disk space a VM thread starts or runs a turn with: a turn
/// can write a few gigabytes, and a nearly full startup disk slows the whole
/// Mac.
pub const MIN_FREE_BYTES: u64 = 10_000_000_000;

/// Refuse to start a VM thread's turn on a nearly full disk.
fn check_disk(config: &Config) -> Result<(), String> {
    let root = workspaces_root(config);
    std::fs::create_dir_all(&root).map_err(|e| format!("Couldn't create {}: {e}", root.display()))?;
    let free = fs2::available_space(&root).map_err(|e| format!("Couldn't check the free disk space: {e}"))?;
    enough_space(free)
}

fn enough_space(free: u64) -> Result<(), String> {
    if free >= MIN_FREE_BYTES {
        return Ok(());
    }
    Err(format!(
        "Only {:.1} GB of disk is free on this machine, and a VM thread needs at least {} GB to work in. \
         Free some space, then try again.",
        free as f64 / 1e9,
        MIN_FREE_BYTES / 1_000_000_000
    ))
}

/// Free the disk of idle threads: after [`BUILD_OUTPUT_KEPT`] their build
/// output and caches go; after [`WORKBENCH_KEPT`] their whole workbench
/// (`/work`) and session store, so a later reply starts a new session with
/// the whole conversation. Also deletes VMs a crash or an older Alloy left.
/// Runs as Alloy starts, and every few hours while it runs.
pub async fn sweep(config: &Config, sandbox: &Arc<dyn Sandbox>) {
    sandbox.sweep().await;
    sweep_workbenches(&workspaces_root(config), std::time::SystemTime::now());
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// When a thread last ran: `last-turn` is touched as each turn starts. Older
/// state, from before it was, goes by its folders, which clearing its build
/// output would make look new.
fn last_turn(state: &Path) -> Option<std::time::SystemTime> {
    modified(&state.join("last-turn")).or_else(|| ["work", "claude"].iter().filter_map(|d| modified(&state.join(d))).max())
}

fn sweep_workbenches(root: &Path, now: std::time::SystemTime) {
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let state = entry.path();
        let Some(last) = last_turn(&state) else { continue };
        let idle = now.duration_since(last).unwrap_or_default();
        if idle <= BUILD_OUTPUT_KEPT {
            continue;
        }
        if idle <= WORKBENCH_KEPT {
            let cleared = state.join("build-output-cleared");
            // Once in each idle spell.
            if modified(&cleared).is_none_or(|at| at < last) {
                clear_build_output(&state.join("work"));
                let _ = std::fs::write(&cleared, b"");
            }
            continue;
        }
        for dir in ["work", "claude"] {
            if state.join(dir).exists() {
                tracing::info!("removing the idle workbench {}", state.join(dir).display());
                if let Err(e) = std::fs::remove_dir_all(state.join(dir)) {
                    tracing::warn!("couldn't remove {}: {e}", state.join(dir).display());
                }
            }
        }
    }
}

/// Delete what a workbench can make again: download caches, `node_modules`,
/// and folders tagged as caches (`CACHEDIR.TAG`, as Cargo's `target` is).
/// The checkouts, the tools installed under `.local` and the session stay.
fn clear_build_output(work: &Path) {
    let remove = |dir: &Path| {
        tracing::info!("clearing the idle build output {}", dir.display());
        if let Err(e) = std::fs::remove_dir_all(dir) {
            tracing::warn!("couldn't remove {}: {e}", dir.display());
        }
    };
    for cache in CACHES {
        let dir = work.join(cache);
        if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            remove(&dir);
        }
    }
    fn walk(dir: &Path, depth: usize, remove: &dyn Fn(&Path)) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            // Not followed through links: a real folder only.
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            // `.local` holds installed tools (npm -g keeps a node_modules
            // there); the caches beside it went above; `.git` is history.
            if (depth == 0 && name.starts_with('.')) || name == ".git" {
                continue;
            }
            let path = entry.path();
            if name == "node_modules" || path.join("CACHEDIR.TAG").is_file() {
                remove(&path);
            } else if depth < 8 {
                walk(&path, depth + 1, remove);
            }
        }
    }
    walk(work, 0, &remove);
}

/// Whether `model` runs on the Claude Code provider.
fn is_claude(config: &Config, model: &str) -> bool {
    let Some((provider, _)) = model.split_once('/') else { return false };
    config
        .providers
        .iter()
        .any(|p| p.id == provider && p.kind == ProviderKind::Cli && p.adapter == Some(CliAdapter::Claude))
}

/// The Claude token workspaces authenticate with: the Claude provider's
/// `oauthToken`. The host's own login lives in its keychain, out of reach of a
/// VM, and is never copied.
fn claude_token(config: &Config) -> Result<String, String> {
    config
        .providers
        .iter()
        .filter(|p| p.adapter == Some(CliAdapter::Claude))
        .find_map(|p| p.oauth_token.clone().filter(|t| !t.is_empty()))
        .ok_or_else(|| {
            "A VM thread needs a Claude token: run `claude setup-token` and set `oauthToken` on \
             the Claude provider in config.yaml."
                .into()
        })
}

/// The vault folder of a workspace's results, `outputs/<its conversation's
/// file name>`: named once, on its first turn, and kept, since the
/// conversation's file is renamed with its title.
async fn output_dir(vault: &Vault, state: &Path, conversation_id: &str) -> anyhow::Result<String> {
    let remembered = state.join("output");
    if let Some(dir) = std::fs::read_to_string(&remembered).ok().map(|d| d.trim().to_string()).filter(|d| !d.is_empty()) {
        return Ok(dir);
    }
    let stem = match crate::vault_writer::find_conversation_file(vault, conversation_id).await {
        Ok(file) => file.file_stem().map(|s| s.to_string_lossy().into_owned()),
        Err(_) => None,
    }
    .unwrap_or_else(|| conversation_id.to_string());
    let dir = format!("outputs/{stem}");
    std::fs::create_dir_all(state)?;
    std::fs::write(&remembered, &dir)?;
    Ok(dir)
}

/// Delete every symbolic link under `dir`. The VM can make links there that
/// point anywhere on this machine, and Alloy, syncing and other models read
/// the vault; files the agent made are copied in, never linked.
fn remove_links(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if let Err(e) = std::fs::remove_file(&path) {
                    tracing::warn!("couldn't remove the link {}: {e}", path.display());
                }
            }
            Ok(meta) if meta.is_dir() => remove_links(&path),
            _ => {}
        }
    }
}

/// The files under `dir` changed since `since`, as paths relative to it, in
/// order: what the agent made or updated this turn. Hidden ones (a page's
/// saved data among them) are left out.
fn changed_files(dir: &Path, since: std::time::SystemTime) -> Vec<String> {
    fn walk(dir: &Path, prefix: &str, since: std::time::SystemTime, depth: usize, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else { continue };
            if name.starts_with('.') || meta.file_type().is_symlink() {
                continue;
            }
            let rel = format!("{prefix}{name}");
            if meta.is_dir() && depth < 4 {
                walk(&entry.path(), &format!("{rel}/"), since, depth + 1, out);
            } else if meta.is_file() && meta.modified().is_ok_and(|m| m >= since) {
                out.push(rel);
            }
        }
    }
    let mut files = Vec::new();
    walk(dir, "", since, 0, &mut files);
    files.sort();
    files
}

/// The line that ends a turn's reply when it changed files in `/out`: each
/// one a link the app shows as a chip that opens it. A page is what the turn
/// made, so it stands for the rest: its scripts, styles and data are "and N
/// more files", a link to the folder that opens on the page.
fn files_line(output: &str, files: &[String]) -> Option<String> {
    const SHOWN: usize = 12;
    if files.is_empty() {
        return None;
    }
    let link = |f: &str| format!("[{}](<vault:{output}/{f}>)", f.replace(['[', ']', '<', '>'], ""));
    if let Some(page) = main_page(files) {
        let mut line = format!("{FILES_PREFIX}{}", link(page));
        match files.len() - 1 {
            0 => {}
            1 => line += &format!(" · [and 1 more file](<vault:{output}>)"),
            n => line += &format!(" · [and {n} more files](<vault:{output}>)"),
        }
        return Some(line);
    }
    let mut links: Vec<String> = files
        .iter()
        .take(SHOWN)
        .map(|f| link(f))
        .collect();
    if files.len() > SHOWN {
        links.push(format!("[{} more](<vault:{output}>)", files.len() - SHOWN));
    }
    Some(format!("{FILES_PREFIX}{}", links.join(" · ")))
}

/// The page among a turn's files, at the top of `/out`: `index.html`, else
/// the first page there. As the app's `mainFile` picks it.
fn main_page(files: &[String]) -> Option<&str> {
    let top = || files.iter().map(String::as_str).filter(|f| !f.contains('/'));
    let is_page = |f: &&str| {
        let lower = f.to_ascii_lowercase();
        lower.ends_with(".html") || lower.ends_with(".htm")
    };
    top().find(|f| f.eq_ignore_ascii_case("index.html")).or_else(|| top().find(is_page))
}

/// How the files line starts. `crate::threads` keeps it in the parent's notice.
pub const FILES_PREFIX: &str = "**Files:** ";

/// The workspace a conversation runs in, if it is one.
pub async fn header(vault: &Vault, conversation_id: &str) -> Option<WorkspaceHeader> {
    let file = crate::vault_writer::find_conversation_file(vault, conversation_id).await.ok()?;
    crate::threads::read_header(&file)?.workspace
}

/// The provider for a turn in `conversation_id`: its workspace's VM when it
/// is one (`Ok(Some)`), or `Ok(None)` to use the model's own provider.
pub async fn provider_for(
    vault: &Arc<Vault>,
    tools: &ToolRegistry,
    conversation_id: &str,
    model: &str,
) -> Result<Option<ProviderArc>, String> {
    let Some(header) = header(vault, conversation_id).await else { return Ok(None) };
    if header.agent != "claude" {
        return Err(format!("This VM thread's agent, {}, isn't supported.", header.agent));
    }
    if !is_claude(&tools.config, model) {
        return Err("This conversation is a VM thread, which runs Claude Code: choose a Claude model to continue it.".into());
    }
    Ok(Some(Arc::new(WorkspaceProvider {
        vault: vault.clone(),
        sandbox: tools.sandbox.clone(),
        config: tools.config.clone(),
        conversation_id: conversation_id.to_string(),
        header,
        turn_limit: TURN_LIMIT,
    })))
}

/// Runs one conversation's turns in its VM.
pub struct WorkspaceProvider {
    vault: Arc<Vault>,
    sandbox: Arc<dyn Sandbox>,
    config: Arc<Config>,
    conversation_id: String,
    header: WorkspaceHeader,
    turn_limit: Duration,
}

impl WorkspaceProvider {
    async fn run(&self, name: &str, req: StreamRequest) -> anyhow::Result<StreamResult> {
        self.sandbox.available().await.map_err(anyhow::Error::msg)?;
        check_disk(&self.config).map_err(anyhow::Error::msg)?;
        let claude = claude_token(&self.config).map_err(anyhow::Error::msg)?;
        let github = match &self.header.repo {
            Some(repo) => {
                let app = self
                    .config
                    .workspaces
                    .as_ref()
                    .and_then(|w| w.github_app.as_ref())
                    .ok_or_else(|| anyhow::anyhow!("This workspace has a repository, but no GitHub App is set up in config.yaml (workspaces.githubApp)."))?;
                Some(github::repo_token(app, repo).await.map_err(anyhow::Error::msg)?)
            }
            None => None,
        };

        // This turn's secrets, in files only this user can read, deleted when
        // the turn ends however it ends.
        let secrets = tempfile::Builder::new().prefix("alloy-ws-").tempdir()?;
        let mut env_files = vec![secret_file(secrets.path(), "claude.env", &[("CLAUDE_CODE_OAUTH_TOKEN", &claude)])?];
        let github_env = match &github {
            Some(token) => Some(secret_file(secrets.path(), "github.env", &[("GH_TOKEN", token)])?),
            None => None,
        };
        env_files.extend(github_env.clone());

        let state = state_dir(&self.config, &self.conversation_id);
        let (work, sessions) = (state.join("work"), state.join("claude"));
        let output = output_dir(&self.vault, &state, &self.conversation_id).await?;
        std::fs::write(state.join("last-turn"), b"")?;
        let out = self.vault.resolve(&output)?;
        let started = std::time::SystemTime::now();
        self.sandbox
            .start(name, &[(&work, "/work"), (&out, "/out"), (&sessions, "/home/agent/.claude")])
            .await
            .map_err(anyhow::Error::msg)?;
        if let (Some(repo), Some(github_env)) = (&self.header.repo, &github_env) {
            // git asks gh for this turn's token; a remote URL with an older
            // token baked in would otherwise outlive it.
            let setup = format!(
                "gh auth setup-git && git config --global user.name 'Alloy' \
                 && git config --global user.email 'alloy@users.noreply.github.com' \
                 && if [ -d /work/repo/.git ]; then git -C /work/repo remote set-url origin https://github.com/{repo}.git; fi"
            );
            let argv = ["sh".to_string(), "-c".to_string(), setup];
            let mut cmd = self.sandbox.exec(name, std::slice::from_ref(github_env), &[], &argv);
            let output = cmd.stdin(std::process::Stdio::null()).output().await?;
            if !output.status.success() {
                anyhow::bail!("Couldn't set up git in the VM: {}", String::from_utf8_lossy(&output.stderr).trim());
            }
        }

        let session_file = state.join("session");
        let session = std::fs::read_to_string(&session_file)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && has_transcript(&sessions, s));
        let mut argv: Vec<String> = [
            "claude",
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "--verbose",
            "--dangerously-skip-permissions",
            "--model",
        ]
        .map(str::to_string)
        .to_vec();
        argv.push(req.model.clone());
        argv.push("--append-system-prompt".into());
        let memory = std::fs::read_to_string(self.vault.root().join("memory.md")).ok();
        argv.push(system_prompt(self.header.repo.as_deref(), memory.as_deref()));
        if let Some(effort) = &req.effort {
            argv.push("--effort".into());
            argv.push(effort.clone());
        }
        if let Some(session) = &session {
            argv.push("--resume".into());
            argv.push(session.clone());
        }
        let mut cmd = self.sandbox.exec(name, &env_files, &[("MAX_THINKING_TOKENS", "10000")], &argv);
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        crate::providers::own_process_group(&mut cmd);
        let mut child = cmd.spawn()?;

        let message = json!({
            "type": "user",
            "message": { "role": "user", "content": user_content(&req.messages, session.is_some()) },
        });
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(format!("{message}\n").as_bytes()).await?;
            stdin.shutdown().await?;
        }
        let turn = crate::providers::cli_claude::read_turn(&mut child, &req.delta_tx, req.tool_sink.as_ref(), req.cancel.clone()).await?;
        if let Some(id) = turn.session_id.filter(|id| Some(id) != session.as_ref()) {
            std::fs::write(&session_file, id)?;
        }
        let mut result = turn.result;
        remove_links(&out);
        // A second early, so a file written as the VM started still counts.
        let since = started.checked_sub(Duration::from_secs(1)).unwrap_or(started);
        if let Some(line) = files_line(&output, &changed_files(&out, since)) {
            result.content = format!("{}\n\n{line}", result.content.trim_end());
        }
        Ok(result)
    }
}

#[async_trait]
impl Provider for WorkspaceProvider {
    async fn stream(&self, req: StreamRequest) -> anyhow::Result<StreamResult> {
        let name = container_name(&self.conversation_id);
        let result = tokio::time::timeout(self.turn_limit, self.run(&name, req)).await;
        // Between turns there is no VM: nothing runs, nothing holds a token
        // that still works, and only the task's folders keep disk.
        self.sandbox.stop(&name).await;
        // However the turn ended, no link it made stays in the vault.
        let state = state_dir(&self.config, &self.conversation_id);
        if let Some(output) = std::fs::read_to_string(state.join("output")).ok() {
            if let Ok(out) = self.vault.resolve(output.trim()) {
                remove_links(&out);
            }
        }
        match result {
            Ok(result) => result,
            Err(_) => anyhow::bail!(
                "This VM thread's turn reached its {}-minute limit and was stopped. Reply to continue where it left off.",
                self.turn_limit.as_secs() / 60
            ),
        }
    }

    async fn generate_title(&self, user_msg: &str, _assistant_msg: &str, _model: &str) -> String {
        crate::providers::fallback_title(user_msg)
    }

    /// The agent brings its own tools.
    fn supports_tools(&self, _model: &str) -> bool {
        false
    }
}

/// Whether Claude Code's store has `session`'s transcript, so it can resume
/// it. A task from before the store was kept in its own folder has none: it
/// starts a new session, given the whole conversation.
fn has_transcript(store: &Path, session: &str) -> bool {
    let file = format!("{session}.jsonl");
    std::fs::read_dir(store.join("projects"))
        .into_iter()
        .flatten()
        .flatten()
        .any(|project| project.path().join(&file).is_file())
}

/// Write `KEY=value` lines to a new file only this user can read.
fn secret_file(dir: &Path, name: &str, vars: &[(&str, &str)]) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let path = dir.join(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&path)?;
    for (key, value) in vars {
        writeln!(file, "{key}={value}")?;
    }
    Ok(path)
}

/// The message the agent gets: the latest one when it resumes its session
/// (it has the rest), or the whole conversation when it has no session yet.
fn user_content(messages: &[ChatMessage], resuming: bool) -> Value {
    let turns: Vec<ChatMessage> = messages
        .iter()
        .filter(|m| !matches!(m, ChatMessage::System { .. }))
        .cloned()
        .collect();
    let from = if resuming {
        turns.iter().rposition(|m| matches!(m, ChatMessage::User { .. })).unwrap_or(0)
    } else {
        0
    };
    crate::providers::cli_claude::message_content(&turns[from..])
}

/// What the agent is told: where it is, how to deliver, and the user's memory
/// note. Nothing else of the vault goes into the VM.
fn system_prompt(repo: Option<&str>, memory: Option<&str>) -> String {
    let mut prompt = String::from(
        "You are working in a sandboxed Linux VM, started from Alloy as a background VM thread. \
         Nothing of the user's own computer is reachable from here, and only two folders are \
         kept between turns. /work is your workbench, for checkouts, dependencies and builds. \
         /out is a folder in the user's notes vault: put there what the user should see, and \
         only finished results (a page, a report, images, data), never dependencies or build \
         output. Each file you add or change in /out is linked under your reply, and the user \
         opens it in Alloy, on any of their devices. Web pages there run in a locked-down \
         frame: make each page self-contained, or load its own files with relative <script>, \
         <link> and <img> tags (classic scripts, not type=module), since fetch() of other files \
         won't work; a page may keep data in localStorage, and Alloy saves it. Installed: git, \
         gh, Node, Python 3 with pip and venv, Rust (stable, with clippy and rustfmt), a C \
         compiler and make, ripgrep, jq, and a headless Chromium for checking pages \
         (`chromium`, or Playwright's `require('playwright').chromium` to open and screenshot \
         them). You aren't root and can't use apt: for a tool usually installed that way, use \
         a pip or npm package that ships it (such as ffmpeg-static) or a static binary in \
         /work/.local/bin. What you install with pip, npm (including -g), cargo, go or uv goes \
         under /work and is still there next turn; anything else is gone when the turn ends. After a few \
         idle days, build output, node_modules and download caches under /work are cleared to save \
         disk: rebuild or reinstall them when they're missing. If a project's own Playwright \
         wants a different Chromium build than the one installed, run `npx playwright install \
         --only-shell chromium` in the project; it downloads into /work and is kept. WebKit and \
         Firefox can't run here: say so when a project's tests need them. Don't download other \
         browsers or large tools only to double-check your work. Links (symlinks) are deleted from /out. Nobody \
         is watching while you work, so don't stop to ask questions: make reasonable \
         assumptions, say what they were, and finish the task. The user may reply later; you \
         will resume this session then.\n\n",
    );
    if let Some(repo) = repo {
        prompt += &format!(
            "The task's repository is https://github.com/{repo}. Clone it into /work/repo if it \
             isn't there yet. Work on a branch named alloy/<short-topic>, never on the default \
             branch. git and gh are signed in as a GitHub App that can push branches and open \
             pull requests in this repository only; it cannot push to the default branch or \
             merge. When the work is ready, run the project's tests, push the branch, and open a \
             draft pull request, or update the one you opened before, describing what changed and \
             the test results.\n\n"
        );
    }
    if let Some(memory) = memory.map(str::trim).filter(|m| !m.is_empty()) {
        prompt += &format!("# The user's memory note\n\n{memory}\n\n");
    }
    prompt += "Begin your final reply with one or two sentences summing up the outcome, with any \
               links (such as the pull request): the user reads it here.";
    prompt
}

/// Whether VM threads can run here: a Claude token is set and this machine
/// can run VMs. The tool is offered only then.
pub async fn can_run(registry: &ToolRegistry) -> Result<(), String> {
    claude_token(&registry.config)?;
    registry.sandbox.available().await
}

/// Models a workspace may run: Claude models among those a thread may use.
async fn claude_models(registry: &ToolRegistry, parent_model: &str) -> Vec<String> {
    crate::threads::allowed_models(registry, parent_model)
        .await
        .into_iter()
        .filter(|m| is_claude(&registry.config, m))
        .collect()
}

/// `spawn_vm_thread`'s `model` description for one turn.
pub async fn model_choices(registry: &ToolRegistry, parent_model: &str) -> String {
    let models = claude_models(registry, parent_model).await;
    format!(
        "Optional Claude model for the agent. Omit it for the default ({}). Allowed: {}.",
        models.first().map(String::as_str).unwrap_or("none available"),
        models.iter().map(|m| format!("`{m}`")).collect::<Vec<_>>().join(", ")
    )
}

/// The `spawn_vm_thread` tool. From a cloud model's chat it starts the thread at
/// once: the agent is a cloud model too, so the brief takes nothing anywhere
/// the chat's own model hasn't already seen. From a local model's chat, whose
/// material may be private, the user approves exactly this brief first
/// (`routes::proposal`), as for `spawn_thread`.
pub async fn execute_tool(registry: &Arc<ToolRegistry>, ctx: &ToolContext, input: &Value) -> Result<String, String> {
    let Some(caller) = ctx.thread.as_ref() else {
        return Err("spawn_vm_thread is only available in an ordinary chat.".into());
    };
    can_run(registry).await?;
    check_disk(&registry.config)?;
    let required = |key: &str| {
        input_string(input, key)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("Missing required parameter: {key}"))
    };
    let title = required("title")?;
    let brief = required("brief")?;
    let repo = input_string(input, "repo").map(str::trim).filter(|r| !r.is_empty()).map(str::to_string);
    if let Some(repo) = repo.as_deref() {
        if !valid_repo(repo) {
            return Err(format!("{repo} isn't a GitHub repository name: use owner/name."));
        }
        if registry.config.workspaces.as_ref().and_then(|w| w.github_app.as_ref()).is_none() {
            return Err("A VM thread can't be given a repository until a GitHub App is set up (workspaces.githubApp in config.yaml).".into());
        }
    }
    let models = claude_models(registry, &caller.parent_model).await;
    let model = match input_string(input, "model").map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) if models.iter().any(|allowed| allowed == m) => m.to_string(),
        Some(m) => return Err(format!("{m} can't run a workspace. Use one of: {}.", models.join(", "))),
        None => models.first().cloned().ok_or(
            "A VM thread runs Claude Code, and no Claude model is available: make one the default or a favorite.",
        )?,
    };
    let effort = caller.runtime.check_effort(&model, input_string(input, "effort")).await?;
    if ctx.model_is_local {
        return Ok(format!(
            "{} It has NOT been started: the brief would go from this local conversation to a \
             cloud agent, so the user will review it in this conversation and approve or reject \
             it. Tell them it's waiting for their approval.",
            proposal_result(&model)
        ));
    }
    let parent_id = ctx
        .conversation_id
        .as_deref()
        .and_then(|c| c.strip_prefix("conversations/"))
        .ok_or("spawn_vm_thread needs a conversation to start from.")?;
    let spawned = caller
        .runtime
        .spawn_vm(crate::threads::ThreadSpec {
            parent_id: parent_id.to_string(),
            title,
            brief,
            model: model.clone(),
            cloud_trust_only: true,
            private: ctx.read_private_this_turn(),
            workspace: Some(WorkspaceHeader { agent: "claude".into(), repo }),
            effort,
        })
        .await?;
    Ok(match spawned {
        crate::threads::Spawned::Thread(started) => format!(
            "Started VM thread [[{}]] on {model}. It runs in the background, and its result and \
             files stay in the thread. Give the user the link.",
            started.path
        ),
        crate::threads::Spawned::Recast => format!(
            "This conversation becomes the VM thread when your reply ends: the agent ({model}) \
             starts here from your brief, which the user will see below your reply. Finish with \
             one or two short lines on what the agent will do; don't repeat the brief, and give \
             no link."
        ),
    })
}

/// Stop the VM of a workspace thread that was interrupted.
pub async fn stop(sandbox: &Arc<dyn Sandbox>, conversation_id: &str) {
    sandbox.stop(&container_name(conversation_id)).await;
}

#[cfg(test)]
mod tests;
