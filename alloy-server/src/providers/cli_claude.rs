//! Claude Code CLI provider.
//!
//! Shells out to the `claude` binary in non-interactive print mode (`claude -p`)
//! so calls bill against the user's Claude Pro/Max **subscription** instead of an
//! API key — there is no HTTP API that bills the subscription, so the CLI is the
//! only mechanism. Output is the CLI's `stream-json` NDJSON, which we parse back
//! into Alloy's streaming text + `StreamResult`.
//!
//! Tool parity via MCP: Claude Code runs its own agent loop and can't accept
//! Alloy's tool definitions, so we point it at Alloy's own MCP endpoint
//! (`/api/mcp`) and hard-disable its native host tools. Claude then calls
//! `mcp__alloy__*`, which dispatch through the same `ToolRegistry::execute` as
//! every other provider — identical tools, vault scoping, and side effects.
//! `supports_tools()` stays false (Alloy doesn't attach ToolDefinitions to the
//! cli request — Claude Code discovers them via MCP `tools/list`).
//!
//! Auth: with `ANTHROPIC_API_KEY`/`ANTHROPIC_AUTH_TOKEN` present, Claude Code
//! silently switches to API billing — so we scrub both from the child env. A
//! configured `oauth_token` (`claude setup-token`) is injected as
//! `CLAUDE_CODE_OAUTH_TOKEN`; otherwise we rely on the host's `claude` login.

use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::config::ProviderConfig;
use crate::providers::{
    AttachmentData, ChatMessage, DiscoveredModel, Provider, ProviderStreamEvent, StreamRequest,
    StreamResult, Usage,
};
use crate::types::{ToolCall, ToolResult};

/// Claude Code's built-in tools that reach this machine or stand in for
/// Alloy's own. A backstop: chats already allow none of Claude Code's tools
/// (`--tools ""`, see `chat_tools`). `Skill` in particular must stay off so the
/// model uses Alloy's `use_skill`, not Claude Code's skills, which can shell
/// out; Cron and Task tools so they aren't taken for Alloy's scheduled tasks.
const DISALLOWED_NATIVE_TOOLS: &[&str] = &[
    "Bash",
    "BashOutput",
    "KillShell",
    "Read",
    "Edit",
    "Write",
    "MultiEdit",
    "NotebookEdit",
    "Glob",
    "Grep",
    "WebSearch",
    "WebFetch",
    "Task",
    "TaskCreate",
    "TaskGet",
    "TaskList",
    "TaskUpdate",
    "TodoWrite",
    "CronCreate",
    "CronDelete",
    "CronList",
    "Skill",
    "SlashCommand",
    "AskUserQuestion",
    "Workflow",
    "EnterPlanMode",
    "ExitPlanMode",
];

/// Bound on Claude Code's internal agent loop, so a misbehaving turn can't spin.

/// Extended-thinking budget (tokens). Claude Code only surfaces `thinking`
/// blocks when `MAX_THINKING_TOKENS` is set; without it, the reasoning
/// disclosure never has content. Sonnet/Opus think when a prompt warrants it and
/// skip it for trivial ones; Haiku ignores this safely. "think hard" level.
const CLAUDE_THINKING_BUDGET: &str = "10000";

/// Well-known absolute install locations for the `claude` binary, searched when
/// it isn't explicitly configured. A macOS app launched from Finder/Dock does
/// NOT inherit the user's shell PATH (it gets `/usr/bin:/bin:/usr/sbin:/sbin`),
/// so a bare `claude` — installed under Homebrew or the native installer — won't
/// be found. We resolve to an absolute path instead.
fn resolve_claude_binary(configured: Option<&str>) -> String {
    // 1. Explicit `CLAUDE_CODE_PATH` wins (even if it doesn't exist yet — respect
    //    the user's intent and let the spawn surface a clear error).
    if let Some(c) = configured.filter(|c| !c.is_empty()) {
        return c.to_string();
    }
    // 2. Search known install locations.
    let home = std::env::var("HOME").unwrap_or_default();
    let candidates = [
        "/opt/homebrew/bin/claude".to_string(), // Homebrew (Apple Silicon)
        "/usr/local/bin/claude".to_string(),    // Homebrew (Intel) / npm global
        format!("{home}/.claude/local/claude"), // Claude Code native installer
        format!("{home}/.local/bin/claude"),
        format!("{home}/.bun/bin/claude"),
        format!("{home}/.npm-global/bin/claude"),
    ];
    for c in candidates {
        if std::path::Path::new(&c).exists() {
            return c;
        }
    }
    // 3. Fall back to a PATH lookup (works when Alloy is launched from a shell).
    "claude".to_string()
}

pub struct CliClaudeProvider {
    login_rejected: std::sync::atomic::AtomicBool,
    /// Path to (or name of) the `claude` binary.
    command: String,
    /// Optional `claude setup-token` value, injected as `CLAUDE_CODE_OAUTH_TOKEN`.
    oauth_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeModelOption {
    value: String,
    #[serde(default)]
    resolved_model: Option<String>,
    display_name: String,
    #[serde(default)]
    disabled: bool,
    /// Lowest first, e.g. low, medium, high, xhigh, max. Claude Code names no
    /// default level, so an unset effort is Auto: no `--effort` at all.
    #[serde(default)]
    supported_effort_levels: Vec<String>,
}

impl CliClaudeProvider {
    pub fn new(cfg: &ProviderConfig) -> Self {
        Self {
            login_rejected: Default::default(),
            command: resolve_claude_binary(cfg.command.as_deref()),
            oauth_token: cfg.oauth_token.clone().filter(|t| !t.is_empty()),
        }
    }

    /// Ask Claude Code for the same account- and policy-filtered catalog used by
    /// its interactive `/model` picker. `list_models` is a metadata-only control
    /// request in the stream/SDK protocol; it does not start an inference turn.
    pub(crate) async fn discover_models(&self) -> Result<Vec<DiscoveredModel>, String> {
        const REQUEST_ID: &str = "alloy-list-models";
        let mut cmd = self.command();
        cmd.arg("-p")
            .arg("--safe-mode")
            .arg("--input-format")
            .arg("stream-json")
            .arg("--output-format")
            .arg("stream-json")
            .arg("--verbose")
            .arg("--tools")
            .arg("")
            .arg("--mcp-config")
            .arg(r#"{"mcpServers":{}}"#)
            .arg("--strict-mcp-config")
            .arg("--no-session-persistence")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to launch `{}`: {e}", self.command))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Claude CLI discovery stdin unavailable".to_string())?;
        stdin
            .write_all(
                format!(
                    "{}\n",
                    json!({
                        "type": "control_request",
                        "request_id": REQUEST_ID,
                        "request": {"subtype": "list_models"}
                    })
                )
                .as_bytes(),
            )
            .await
            .map_err(|e| format!("Claude CLI discovery input failed: {e}"))?;
        stdin
            .flush()
            .await
            .map_err(|e| format!("Claude CLI discovery input failed: {e}"))?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Claude CLI discovery stdout unavailable".to_string())?;
        let mut lines = BufReader::new(stdout).lines();
        let response = tokio::time::timeout(Duration::from_secs(8), async {
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(event) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if event.get("type").and_then(Value::as_str) == Some("control_response")
                    && event
                        .pointer("/response/request_id")
                        .and_then(Value::as_str)
                        == Some(REQUEST_ID)
                {
                    return Some(event);
                }
            }
            None
        })
        .await;

        super::kill_tree(&mut child);
        let _ = child.wait().await;
        match response {
            Ok(Some(event)) => parse_model_control_response(&event),
            Ok(None) => Err("Claude CLI closed before model discovery completed".to_string()),
            Err(_) => Err("Claude CLI model discovery timed out".to_string()),
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.command);
        super::own_process_group(&mut cmd);
        // Run from a neutral dir so the child can't pick up a project CLAUDE.md
        // / .claude (e.g. Alloy's own repo) as implicit context. Streaming
        // overrides this to the vault so read tools resolve there.
        cmd.current_dir(std::env::temp_dir());
        // Prepend the common CLI install dirs to PATH so the child (and anything
        // it shells out to) is found even when Alloy was launched from Finder/Dock
        // with a minimal PATH.
        let home = std::env::var("HOME").unwrap_or_default();
        let existing = std::env::var("PATH").unwrap_or_default();
        cmd.env(
            "PATH",
            format!("/opt/homebrew/bin:/usr/local/bin:{home}/.local/bin:{existing}"),
        );
        // Force subscription billing: scrub API-key auth, optionally inject the
        // subscription OAuth token.
        cmd.env_remove("ANTHROPIC_API_KEY");
        cmd.env_remove("ANTHROPIC_AUTH_TOKEN");
        if let Some(token) = &self.oauth_token {
            cmd.env("CLAUDE_CODE_OAUTH_TOKEN", token);
        }
        cmd
    }

    /// Base command shared by streaming and one-shot calls: print mode, no MCP,
    /// neutral settings, subscription auth. The caller adds tool flags (an empty
    /// set for one-shot completions, the allow-list for streaming chat).
    fn base_command(&self, model: &str) -> Command {
        let mut cmd = self.command();
        cmd.arg("-p")
            .arg("--model")
            .arg(model)
            .arg("--permission-mode")
            .arg("default")
            // Ignore the user's own MCP servers; each caller supplies its own
            // `--mcp-config` (none for one-shots, Alloy's bridge for streaming).
            .arg("--strict-mcp-config")
            // Only load ~/.claude settings, not project/local ones.
            .arg("--setting-sources")
            .arg("user")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// One-shot, non-streaming completion via `--output-format json`. Returns
    /// the `result` text, or `None` on any failure (matches the `complete_once`
    /// fallback contract; also used by title generation).
    async fn run_once(&self, system: Option<&str>, user: &str, model: &str) -> Option<String> {
        let mut cmd = self.base_command(model);
        // One-shot completions never use tools (no MCP servers, empty tool set).
        cmd.arg("--mcp-config").arg(r#"{"mcpServers":{}}"#);
        cmd.arg("--tools").arg("");
        cmd.arg("--output-format").arg("json");
        if let Some(sys) = system.filter(|s| !s.is_empty()) {
            cmd.arg("--system-prompt").arg(sys);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("claude CLI spawn failed ({}): {}", self.command, e);
                return None;
            }
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(user.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }
        let output = match child.wait_with_output().await {
            Ok(o) => o,
            Err(e) => {
                tracing::warn!("claude CLI wait failed: {}", e);
                return None;
            }
        };
        if !output.status.success() {
            tracing::warn!(
                "claude CLI exited {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
            return None;
        }
        let parsed: Value = serde_json::from_slice(&output.stdout).ok()?;
        let text = parsed
            .get("result")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        (!text.is_empty()).then(|| text.to_string())
    }
}

fn parse_model_control_response(event: &Value) -> Result<Vec<DiscoveredModel>, String> {
    if event.pointer("/response/subtype").and_then(Value::as_str) != Some("success") {
        let error = event
            .pointer("/response/error")
            .and_then(Value::as_str)
            .unwrap_or("Claude CLI model discovery failed");
        return Err(error.to_string());
    }
    let raw_models = event
        .pointer("/response/response/models")
        .cloned()
        .ok_or_else(|| "Claude CLI model response had no catalog".to_string())?;
    let options = serde_json::from_value::<Vec<ClaudeModelOption>>(raw_models)
        .map_err(|e| format!("could not parse Claude CLI model catalog: {e}"))?;
    let mut models = options
        .into_iter()
        .filter(|option| !option.disabled && !option.value.is_empty())
        .map(|option| {
            let resolved = option.resolved_model.as_deref().unwrap_or(&option.value);
            let context_millions = if option.value.contains("[2m]") || resolved.contains("[2m]") {
                Some(2_u64)
            } else if option.value.contains("[1m]") || resolved.contains("[1m]") {
                Some(1_u64)
            } else {
                None
            };
            let is_default = option.value == "default";
            let canonical = resolved
                .strip_suffix("[1m]")
                .or_else(|| resolved.strip_suffix("[2m]"))
                .unwrap_or(resolved);
            let mut name = if canonical.starts_with("claude-") {
                claude_model_display_name(canonical)
            } else {
                option.display_name
            };
            if is_default {
                name.push_str(" · default");
            }
            if let Some(millions) = context_millions {
                name.push_str(&format!(" · {millions}M"));
            }
            DiscoveredModel {
                id: option.value,
                name,
                context_window: Some(context_millions.map(|m| m * 1_000_000).unwrap_or(200_000)),
                is_default,
                efforts: option.supported_effort_levels,
                default_effort: None,
            }
        })
        .collect::<Vec<_>>();

    // Configs created before live discovery used these rolling aliases. Keep an
    // alias when the catalog still offers that family only as a context variant
    // (for example `opus[1m]`), so existing defaults/favorites remain valid.
    for alias in ["opus", "sonnet", "haiku"] {
        if models.iter().any(|model| model.id == alias) {
            continue;
        }
        let variant_prefix = format!("{alias}[");
        if let Some(source) = models
            .iter()
            .find(|model| model.id.starts_with(&variant_prefix))
            .cloned()
        {
            models.push(DiscoveredModel {
                id: alias.to_string(),
                name: format!(
                    "{} · latest",
                    source.name.replace(" · default", "").replace(" · 1M", "")
                ),
                context_window: Some(200_000),
                is_default: false,
                efforts: source.efforts.clone(),
                default_effort: None,
            });
        }
    }

    if models.is_empty() {
        Err("Claude CLI returned no selectable models".to_string())
    } else {
        Ok(models)
    }
}

fn claude_model_display_name(model: &str) -> String {
    let Some(rest) = model.strip_prefix("claude-") else {
        return model.to_string();
    };
    let parts = rest.split('-').collect::<Vec<_>>();
    let Some(family) = parts.first() else {
        return model.to_string();
    };
    let mut name = format!(
        "Claude {}",
        family
            .chars()
            .next()
            .map(|first| first.to_uppercase().collect::<String>() + &family[1..])
            .unwrap_or_default()
    );
    if let Some(major) = parts
        .get(1)
        .filter(|part| part.chars().all(|c| c.is_ascii_digit()))
    {
        name.push(' ');
        name.push_str(major);
        if let Some(minor) = parts
            .get(2)
            .filter(|part| part.len() <= 2 && part.chars().all(|c| c.is_ascii_digit()))
        {
            name.push('.');
            name.push_str(minor);
        }
    }
    if let Some(date) = parts
        .iter()
        .find(|part| part.len() == 8 && part.chars().all(|c| c.is_ascii_digit()))
    {
        name.push_str(&format!(
            " ({}-{}-{})",
            &date[0..4],
            &date[4..6],
            &date[6..8]
        ));
    }
    name
}

/// Give a chat's Claude Code run Alloy's tools and none of its own.
///
/// `--tools ""` allows none of Claude Code's built-in tools, so a tool a later
/// Claude Code adds stays off without Alloy knowing its name. With no
/// ToolSearch to load them on demand, Claude Code lists Alloy's MCP tools in
/// full up front; `ENABLE_TOOL_SEARCH=false` makes sure of that on any version.
/// The deny list stays as a backstop. Without an MCP bridge (server URL
/// unknown) the model runs text-only.
fn chat_tools(cmd: &mut Command, mcp: Option<&crate::providers::McpBridge>) {
    cmd.arg("--tools").arg("");
    cmd.env("ENABLE_TOOL_SEARCH", "false");
    cmd.arg("--disallowedTools").args(DISALLOWED_NATIVE_TOOLS);
    if let Some(mcp) = mcp {
        let url = format!(
            "{}/api/mcp?session={}&token={}",
            mcp.base_url, mcp.session_id, mcp.token
        );
        let cfg = json!({ "mcpServers": { "alloy": { "type": "http", "url": url } } });
        cmd.arg("--mcp-config").arg(cfg.to_string());
        cmd.arg("--allowedTools").arg("mcp__alloy__*");
    } else {
        cmd.arg("--mcp-config").arg(r#"{"mcpServers":{}}"#);
    }
}

/// The turn's effort, when one is chosen. Without it Claude Code uses its
/// own setting (Auto in the picker).
fn effort_arg(cmd: &mut Command, effort: Option<&str>) {
    if let Some(effort) = effort {
        cmd.arg("--effort").arg(effort);
    }
}

#[async_trait]
impl Provider for CliClaudeProvider {
    async fn stream(&self, req: StreamRequest) -> anyhow::Result<StreamResult> {
        let (system, user_text, attachments) = flatten_conversation(&req.messages);
        let attachments = deliverable_attachments(&req.messages, attachments)?;

        let mut cmd = self.base_command(&req.model);
        // Enable extended thinking so the reasoning disclosure has content. Only
        // on the streaming path (chat/tasks/subagents), not title/one-shot calls.
        cmd.env("MAX_THINKING_TOKENS", CLAUDE_THINKING_BUDGET);
        effort_arg(&mut cmd, req.effort.as_deref());
        cmd.arg("--input-format")
            .arg("stream-json")
            .arg("--output-format")
            .arg("stream-json")
            .arg("--include-partial-messages")
            .arg("--verbose")
            .arg("--max-turns")
            .arg(req.execution_policy.cli_agent_turns.to_string());
        chat_tools(&mut cmd, req.mcp.as_ref());
        if let Some(sys) = system.as_deref().filter(|s| !s.is_empty()) {
            cmd.arg("--system-prompt").arg(sys);
        }

        let mut child = cmd.spawn().map_err(|e| {
            anyhow::anyhow!(
                "failed to launch the `claude` CLI at `{}`: {}. Install Claude Code, or set \
                 `CLAUDE_CODE_PATH` in config.yaml to its absolute path (e.g. \
                 /opt/homebrew/bin/claude) — a Finder-launched app doesn't inherit your shell PATH.",
                self.command, e
            )
        })?;

        // Feed the single synthesized user message, then close stdin so the CLI
        // produces one response and exits.
        let input = json!({
            "type": "user",
            "message": { "role": "user", "content": user_message_content(&user_text, &attachments) },
        });
        if let Some(mut stdin) = child.stdin.take() {
            let line = format!("{}\n", input);
            let _ = stdin.write_all(line.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }

        let turn = read_turn(&mut child, &req.delta_tx, req.tool_sink.as_ref(), req.cancel).await;
        match &turn {
            Err(error) if error.is::<ClaudeLoginRejected>() => {
                self.login_rejected.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            Ok(turn) if turn.answered => {
                self.login_rejected.store(false, std::sync::atomic::Ordering::Relaxed);
            }
            _ => {}
        }
        Ok(turn?.result)
    }

    fn needs_login(&self) -> bool {
        self.login_rejected.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn title_model(&self, _conversation_model: &str) -> String {
        // Claude Code accepts a bare alias; provider-prefixed ids are rejected.
        "haiku".to_string()
    }

    async fn generate_title(&self, user_msg: &str, assistant_msg: &str, model: &str) -> String {
        let prompt = format!(
            "Generate a short, descriptive title (3-6 words) for a conversation that started with this exchange. Return ONLY the title, no quotes or punctuation.\n\nUser: {}\n\nAssistant: {}",
            user_msg.chars().take(500).collect::<String>(),
            assistant_msg.chars().take(500).collect::<String>(),
        );
        match self.run_once(None, &prompt, model).await {
            Some(t) => t.chars().take(100).collect(),
            None => user_msg.chars().take(50).collect(),
        }
    }

    async fn complete_once(
        &self,
        system: &str,
        user: &str,
        model: &str,
        _max_tokens: u32,
    ) -> Option<String> {
        self.run_once(Some(system), user, model).await
    }

    /// Text-only: Claude Code can't accept Alloy's tool definitions, so the tool
    /// loop must not attach tools for this provider.
    fn supports_tools(&self, _model: &str) -> bool {
        false
    }

    fn tools_over_mcp(&self) -> bool {
        true
    }

    /// stream-json user messages take Anthropic `document` blocks, so PDFs go
    /// to the model as-is.
    fn supports_pdfs(&self, _model: &str) -> bool {
        true
    }

    fn max_pdf_bytes(&self, _model: &str) -> Option<u64> {
        Some(MAX_PDF_BYTES)
    }
}

/// What one `claude -p` run produced.
pub(crate) struct Turn {
    pub result: StreamResult,
    /// Claude Code's session id, from its first event: `--resume` continues it.
    pub session_id: Option<String>,
    /// The run ended with an answer: it wasn't stopped and didn't fail.
    pub answered: bool,
}

/// Read a running `claude -p --output-format stream-json` to its end: stream
/// its text and thinking, surface its tool calls, and stop it on cancel. Used
/// for chat (this provider) and for workspace turns, where the same CLI runs
/// inside a VM (`crate::workspace`).
pub(crate) async fn read_turn(
    child: &mut tokio::process::Child,
    delta_tx: &tokio::sync::mpsc::UnboundedSender<ProviderStreamEvent>,
    tool_sink: &dyn super::ToolEventSink,
    mut cancel: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<Turn> {
    // Drain stderr concurrently so a chatty child can't deadlock on a full
    // pipe; collected at the end and surfaced only if the run fails.
    let stderr_handle = child.stderr.take().map(|mut stderr| {
        tokio::spawn(async move {
            let mut buf = String::new();
            let _ = stderr.read_to_string(&mut buf).await;
            buf
        })
    });

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("claude CLI produced no stdout"))?;
    let mut lines = BufReader::new(stdout).lines();

    let mut content = String::new();
    let mut result_text: Option<String> = None;
    let mut stop_reason = "end_turn".to_string();
    let mut input_tokens: u32 = 0;
    let mut output_tokens: u32 = 0;
    let mut result_failure = None;
    // Assistant message snapshots repeat already-seen tool_use blocks; only
    // surface each tool call once.
    let mut seen_tool_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut session_id: Option<String> = None;
    // A text block after earlier text (a note between tool calls, then the
    // answer) starts a new paragraph; streamed as is, they ran together.
    let mut new_paragraph = false;

    if *cancel.borrow() {
        super::kill_tree(child);
    }

    loop {
        tokio::select! {
            line = lines.next_line() => {
                match line {
                    Ok(Some(line)) => {
                        if line.trim().is_empty() { continue; }
                        let Ok(v): Result<Value, _> = serde_json::from_str(&line) else { continue };
                        if session_id.is_none() {
                            session_id = v.get("session_id").and_then(Value::as_str).map(str::to_string);
                        }
                        match v.get("type").and_then(Value::as_str) {
                            Some("stream_event") => {
                                if let Some(thinking) = partial_thinking_delta(&v) {
                                    let _ = delta_tx.send(ProviderStreamEvent::Thinking(thinking.to_string()));
                                }
                                if starts_text_block(&v) && !content.trim().is_empty() {
                                    new_paragraph = true;
                                }
                                if let Some(text) = partial_text_delta(&v) {
                                    let text = if std::mem::take(&mut new_paragraph) {
                                        let gap = if content.ends_with("\n\n") { "" } else if content.ends_with('\n') { "\n" } else { "\n\n" };
                                        format!("{gap}{text}")
                                    } else {
                                        text.to_string()
                                    };
                                    content.push_str(&text);
                                    let _ = delta_tx.send(ProviderStreamEvent::Content(text));
                                }
                            }
                            // Claude Code runs its tool loop internally; surface
                            // its tool calls/results as Alloy pills via the sink.
                            Some("assistant") => {
                                for call in extract_tool_uses(&v) {
                                    if seen_tool_ids.insert(call.id.clone()) {
                                        tool_sink.on_tool_use(&call);
                                    }
                                }
                            }
                            Some("user") => {
                                for result in extract_tool_results(&v) {
                                    tool_sink.on_tool_result(&result);
                                }
                            }
                            Some("result") => {
                                if let Some(failure) = result_error(&v) {
                                    result_failure = Some(failure);
                                } else if let Some(t) = v.get("result").and_then(Value::as_str) {
                                    result_text = Some(t.to_string());
                                }
                                if let Some(sr) = v.get("stop_reason").and_then(Value::as_str) {
                                    if !sr.is_empty() { stop_reason = sr.to_string(); }
                                }
                                if let Some(u) = v.get("usage") {
                                    input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0) as u32
                                        + u.get("cache_creation_input_tokens").and_then(Value::as_u64).unwrap_or(0) as u32
                                        + u.get("cache_read_input_tokens").and_then(Value::as_u64).unwrap_or(0) as u32;
                                    output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0) as u32;
                                }
                            }
                            _ => {}
                        }
                    }
                    Ok(None) => break,
                    Err(e) => { tracing::warn!("claude CLI stdout read error: {}", e); break; }
                }
            }
            _ = cancel.changed() => {
                if *cancel.borrow() {
                    super::kill_tree(child);
                    break;
                }
            }
        }
    }

    let status = child.wait().await.ok();
    let cancelled = *cancel.borrow();

    if let Some(error) = result_failure {
        return Err(error);
    }

    // Final content: prefer the authoritative `result` text; if we never
    // streamed it (no partials), emit it now so the UI isn't left empty.
    if content.is_empty() {
        if let Some(t) = &result_text {
            if !t.is_empty() {
                content = t.clone();
                let _ = delta_tx.send(ProviderStreamEvent::Content(t.clone()));
            }
        }
    }

    if !cancelled && content.is_empty() {
        let failed = status.map(|s| !s.success()).unwrap_or(true);
        if failed {
            let stderr_buf = match stderr_handle {
                Some(h) => h.await.unwrap_or_default(),
                None => String::new(),
            };
            let stderr = stderr_buf.trim();
            let hint = if stderr.is_empty() {
                "no output (is `claude` logged in to a Claude subscription? run `claude` once to log in, or set oauth_token)".to_string()
            } else {
                stderr.to_string()
            };
            anyhow::bail!("claude CLI produced no response: {}", hint);
        }
    }

    let usage = if input_tokens > 0 || output_tokens > 0 {
        Some(Usage {
            input_tokens,
            output_tokens,
            response_id: None,
            cost: None, // subscription billing — no per-token cost shown
            duration_ms: None,
            connection_retries: 0,
        })
    } else {
        None
    };

    Ok(Turn {
        result: StreamResult {
            content,
            usage,
            stop_reason,
            tool_calls: Vec::new(),
        },
        session_id,
        answered: !cancelled && result_text.is_some(),
    })
}


/// The Claude CLI silently drops a large PDF: the turn succeeds and the model
/// answers as if nothing was attached (no error, nothing on stderr; the request
/// simply bills no tokens for it). Measured with CLI 2.1.288: 15 MB arrives,
/// 19.5 MB does not. Re-measure if a CLI update moves the cutoff.
const MAX_PDF_BYTES: u64 = 15_000_000;

fn is_oversized_pdf(att: &AttachmentData) -> bool {
    att.is_pdf() && att.decoded_len() > MAX_PDF_BYTES
}

/// Refuse a turn whose own PDF the CLI would silently drop, so the failure is
/// visible in the conversation and the error log instead of a confused reply.
/// An oversized PDF carried over from an earlier turn (see
/// `flatten_conversation`) already failed that turn, so it is left out rather
/// than failing every later message too.
fn deliverable_attachments(
    messages: &[ChatMessage],
    mut attachments: Vec<AttachmentData>,
) -> anyhow::Result<Vec<AttachmentData>> {
    if let Some(ChatMessage::User {
        attachments: latest,
        ..
    }) = messages.last()
    {
        if let Some(att) = latest.iter().find(|a| is_oversized_pdf(a)) {
            anyhow::bail!(
                "{} is {:.1} MB, but Claude only receives PDFs up to {} MB through the CLI (larger ones are silently dropped). Shrink it (in Preview: File → Export → Reduce File Size) or switch to an OpenRouter model.",
                att.filename(),
                att.decoded_len() as f64 / 1e6,
                MAX_PDF_BYTES / 1_000_000
            );
        }
    }
    attachments.retain(|att| !is_oversized_pdf(att));
    Ok(attachments)
}

#[derive(Debug, thiserror::Error)]
#[error("Claude isn't signed in on this machine. Run `claude` here to sign in again, or run `claude setup-token`, set `oauthToken` on the Claude provider in config.yaml, and restart Alloy.")]
pub(crate) struct ClaudeLoginRejected;

fn result_error(result: &Value) -> Option<anyhow::Error> {
    if result.get("is_error").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let text = result.get("result").and_then(Value::as_str).unwrap_or("claude CLI reported an error");
    if result.get("api_error_status").and_then(Value::as_u64) == Some(401) || text.starts_with("Failed to authenticate") {
        return Some(ClaudeLoginRejected.into());
    }
    Some(anyhow::anyhow!("claude CLI: {text}"))
}

/// Pull the system prompt out, flatten the remaining turns into one transcript
/// string, and collect attachments from the latest user turn. `--input-format
/// stream-json` only accepts user messages, so prior assistant turns are
/// rendered as labeled text rather than true assistant-role messages.
fn flatten_conversation(messages: &[ChatMessage]) -> (Option<String>, String, Vec<AttachmentData>) {
    let mut system = None;
    let mut turns: Vec<&ChatMessage> = Vec::new();
    for m in messages {
        match m {
            ChatMessage::System { content } => system = Some(content.clone()),
            // Tool turns can't occur (we never send tools), but skip defensively.
            ChatMessage::Tool { .. } => {}
            other => turns.push(other),
        }
    }

    let latest_attachments = turns
        .iter()
        .rev()
        .find_map(|m| match m {
            ChatMessage::User { attachments, .. } if !attachments.is_empty() => {
                Some(attachments.clone())
            }
            _ => None,
        })
        .unwrap_or_default();

    // Single user turn: pass its text verbatim. Multi-turn: a labeled transcript
    // that ends on the latest user message.
    let text = if turns.len() == 1 {
        match turns[0] {
            ChatMessage::User { content, .. } => content.clone(),
            _ => String::new(),
        }
    } else {
        turns
            .iter()
            .filter_map(|m| match m {
                ChatMessage::User { content, .. } => Some(format!("User: {}", content)),
                ChatMessage::Assistant { content, .. } if !content.is_empty() => {
                    Some(format!("Assistant: {}", content))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    };

    (system, text, latest_attachments)
}

/// The `content` of one stream-json user message carrying `messages` (no
/// system message): their text, flattened as for a chat turn, and the latest
/// attachments. Used by workspace turns (`crate::workspace`).
pub(crate) fn message_content(messages: &[ChatMessage]) -> Value {
    let (_, text, attachments) = flatten_conversation(messages);
    let attachments = deliverable_attachments(messages, attachments).unwrap_or_default();
    user_message_content(&text, &attachments)
}

/// Build the `content` array for a stream-json user message: a text block plus
/// any base64 image or PDF `document` blocks (Anthropic content-block shape).
fn user_message_content(text: &str, attachments: &[AttachmentData]) -> Value {
    let mut parts = vec![json!({ "type": "text", "text": text })];
    for att in attachments {
        let block_type = if att.is_pdf() { "document" } else { "image" };
        parts.push(json!({
            "type": block_type,
            "source": { "type": "base64", "media_type": att.mime_type, "data": att.base64 },
        }));
    }
    Value::Array(parts)
}

/// Whether a wrapped `stream_event` starts a text block.
fn starts_text_block(v: &Value) -> bool {
    let event = &v["event"];
    event["type"] == "content_block_start" && event["content_block"]["type"] == "text"
}

/// Extract incremental visible text from a wrapped `stream_event`.
fn partial_text_delta(v: &Value) -> Option<&str> {
    let event = v.get("event")?;
    if event.get("type").and_then(Value::as_str)? != "content_block_delta" {
        return None;
    }
    let delta = event.get("delta")?;
    if delta.get("type").and_then(Value::as_str)? != "text_delta" {
        return None;
    }
    delta.get("text").and_then(Value::as_str)
}

/// Extract provider-supplied thinking without mixing it into the answer.
fn partial_thinking_delta(v: &Value) -> Option<&str> {
    let event = v.get("event")?;
    if event.get("type").and_then(Value::as_str)? != "content_block_delta" {
        return None;
    }
    let delta = event.get("delta")?;
    if delta.get("type").and_then(Value::as_str)? != "thinking_delta" {
        return None;
    }
    delta.get("thinking").and_then(Value::as_str)
}

/// Pull `tool_use` content blocks out of a full `assistant` message snapshot.
fn extract_tool_uses(v: &Value) -> Vec<ToolCall> {
    message_content_blocks(v)
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
        .filter_map(|b| {
            Some(ToolCall {
                id: b.get("id").and_then(Value::as_str)?.to_string(),
                name: b.get("name").and_then(Value::as_str)?.to_string(),
                input: b.get("input").cloned().unwrap_or_else(|| json!({})),
            })
        })
        .collect()
}

/// Pull `tool_result` content blocks out of a `user` message (the tool results
/// Claude Code fed back into its own loop).
fn extract_tool_results(v: &Value) -> Vec<ToolResult> {
    message_content_blocks(v)
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
        .filter_map(|b| {
            Some(ToolResult {
                tool_use_id: b.get("tool_use_id").and_then(Value::as_str)?.to_string(),
                content: tool_result_text(b.get("content")),
                is_error: b.get("is_error").and_then(Value::as_bool),
            })
        })
        .collect()
}

/// `message.content` array of a wrapped CLI message, or empty.
fn message_content_blocks(v: &Value) -> Vec<Value> {
    v.get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// A `tool_result` block's `content` is either a string or an array of text
/// blocks; normalize to a plain string.
fn tool_result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn text_after_a_tool_call_starts_a_new_paragraph() {
        // Claude Code's stream: a note, a tool call, then the answer, each text
        // its own block. They used to be joined as "…checks.Two failures…".
        let block = |text: &str| {
            [
                json!({"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}}),
                json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}}),
            ]
        };
        let mut lines: Vec<Value> = block("Now I'll run the checks.").into();
        lines.push(json!({"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"t1","name":"Bash","input":{}}}}));
        lines.extend(block("Two failures, both old."));
        lines.extend(block("Done."));
        lines.push(json!({"type":"result","subtype":"success","is_error":false,"result":"Done."}));
        let script = lines.iter().map(|l| format!("'{}'", l.to_string().replace('\'', "'\\''"))).collect::<Vec<_>>().join(" ");
        let mut child = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(format!("printf '%s\\n' {script}"))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (_cancel_tx, cancel) = tokio::sync::watch::channel(false);
        let turn = read_turn(&mut child, &tx, &crate::types::NullSink, cancel).await.unwrap();
        let expected = "Now I'll run the checks.\n\nTwo failures, both old.\n\nDone.";
        assert_eq!(turn.result.content, expected);
        // What streamed to the page reads the same as what was saved.
        let mut streamed = String::new();
        while let Ok(event) = rx.try_recv() {
            if let ProviderStreamEvent::Content(text) = event {
                streamed.push_str(&text);
            }
        }
        assert_eq!(streamed, expected);
    }

    fn user(content: &str) -> ChatMessage {
        ChatMessage::User {
            content: content.into(),
            attachments: vec![],
        }
    }
    fn assistant(content: &str) -> ChatMessage {
        ChatMessage::Assistant {
            content: content.into(),
            tool_calls: vec![],
        }
    }

    #[test]
    fn single_turn_passes_text_verbatim() {
        let msgs = vec![
            ChatMessage::System {
                content: "be brief".into(),
            },
            user("what is 2+2?"),
        ];
        let (system, text, images) = flatten_conversation(&msgs);
        assert_eq!(system.as_deref(), Some("be brief"));
        assert_eq!(text, "what is 2+2?");
        assert!(images.is_empty());
    }

    #[test]
    fn multi_turn_builds_labeled_transcript() {
        let msgs = vec![
            ChatMessage::System {
                content: "sys".into(),
            },
            user("hi"),
            assistant("hello!"),
            user("how are you?"),
        ];
        let (_, text, _) = flatten_conversation(&msgs);
        assert_eq!(text, "User: hi\n\nAssistant: hello!\n\nUser: how are you?");
    }

    #[test]
    fn collects_images_from_latest_user_turn() {
        let img = AttachmentData {
            mime_type: "image/png".into(),
            base64: "AAAA".into(),
            name: None,
        };
        let msgs = vec![
            user("first"),
            assistant("ok"),
            ChatMessage::User {
                content: "look".into(),
                attachments: vec![img],
            },
        ];
        let (_, _, images) = flatten_conversation(&msgs);
        assert_eq!(images.len(), 1);
        let content = user_message_content("look", &images);
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["source"]["media_type"], "image/png");
        assert_eq!(content[1]["source"]["data"], "AAAA");
    }

    fn pdf_of(bytes: usize) -> AttachmentData {
        use base64::{engine::general_purpose::STANDARD as B64, Engine};
        AttachmentData {
            mime_type: "application/pdf".into(),
            base64: B64.encode(vec![0u8; bytes]),
            name: Some("contract.pdf".into()),
        }
    }

    fn user_with(content: &str, attachments: Vec<AttachmentData>) -> ChatMessage {
        ChatMessage::User {
            content: content.into(),
            attachments,
        }
    }

    #[test]
    fn refuses_a_pdf_the_cli_would_silently_drop() {
        let ok = vec![user_with("read", vec![pdf_of(MAX_PDF_BYTES as usize)])];
        let (_, _, atts) = flatten_conversation(&ok);
        assert_eq!(deliverable_attachments(&ok, atts).unwrap().len(), 1);

        let big = vec![user_with("read", vec![pdf_of(19_600_000)])];
        let (_, _, atts) = flatten_conversation(&big);
        let err = deliverable_attachments(&big, atts).unwrap_err().to_string();
        assert!(err.contains("contract.pdf is 19.6 MB"), "{err}");
        assert!(err.contains("15 MB"), "{err}");

        // Images are not subject to the PDF limit.
        let mut image = pdf_of(19_600_000);
        image.mime_type = "image/png".into();
        let msgs = vec![user_with("look", vec![image])];
        let (_, _, atts) = flatten_conversation(&msgs);
        assert!(deliverable_attachments(&msgs, atts).is_ok());
    }

    #[test]
    fn an_earlier_oversized_pdf_is_left_out_not_fatal() {
        // flatten_conversation carries the last attachments forward, so without
        // this an oversized PDF would fail every later message.
        let msgs = vec![
            user_with("read this", vec![pdf_of(19_600_000)]),
            assistant("I can't see it"),
            user("ok, what else?"),
        ];
        let (_, _, atts) = flatten_conversation(&msgs);
        assert_eq!(atts.len(), 1, "carried forward from the earlier turn");
        assert!(deliverable_attachments(&msgs, atts).unwrap().is_empty());
    }

    #[test]
    fn a_rejected_login_becomes_an_actionable_error() {
        // Real CLI 2.1.288 output for an invalid token.
        let invalid = json!({
            "type": "result", "subtype": "success", "is_error": true,
            "result": "Failed to authenticate. API Error: 401 OAuth access token is invalid: TEST_SECRET_CANARY.",
            "api_error_status": 401
        });
        let error = result_error(&invalid).unwrap();
        assert!(error.is::<ClaudeLoginRejected>());
        let msg = error.to_string();
        assert!(msg.starts_with("Claude isn't signed in on this machine"), "{msg}");
        assert!(!msg.contains("TEST_SECRET_CANARY"));
        assert!(msg.contains("claude setup-token"), "{msg}");

        // The expired-session shape seen on the always-on Mac.
        let expired = json!({
            "type": "result", "is_error": true,
            "result": "Failed to authenticate: OAuth session expired and could not be refreshed"
        });
        assert!(result_error(&expired).unwrap().is::<ClaudeLoginRejected>());

        // Unrelated failures keep their own message, even ones mentioning auth.
        for other in [
            json!({"type": "result", "is_error": true, "result": "Prompt is too long", "api_error_status": 400}),
            json!({"type": "result", "is_error": true, "result": "The auth tool returned nothing", "api_error_status": 500}),
        ] {
            assert!(!result_error(&other).unwrap().is::<ClaudeLoginRejected>(), "{other}");
        }
    }

    #[test]
    fn sends_pdfs_as_document_blocks() {
        let pdf = AttachmentData {
            mime_type: "application/pdf".into(),
            base64: "JVBERi0=".into(),
            name: Some("paper.pdf".into()),
        };
        let content = user_message_content("summarize", &[pdf]);
        assert_eq!(content[1]["type"], "document");
        assert_eq!(content[1]["source"]["media_type"], "application/pdf");
        assert_eq!(content[1]["source"]["data"], "JVBERi0=");
    }

    #[test]
    fn extracts_tool_use_from_assistant_message() {
        let v = json!({"type":"assistant","message":{"content":[
            {"type":"text","text":"let me check"},
            {"type":"tool_use","id":"toolu_1","name":"Read","input":{"file_path":"/v/note.md"}}
        ]}});
        let calls = extract_tool_uses(&v);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "toolu_1");
        assert_eq!(calls[0].name, "Read");
        assert_eq!(calls[0].input["file_path"], "/v/note.md");
    }

    #[test]
    fn extracts_tool_result_string_and_array_and_error() {
        let str_form = json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"toolu_1","content":"hello"}
        ]}});
        let r = extract_tool_results(&str_form);
        assert_eq!(r[0].tool_use_id, "toolu_1");
        assert_eq!(r[0].content, "hello");
        assert_eq!(r[0].is_error, None);

        let arr_form = json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"t2","is_error":true,
             "content":[{"type":"text","text":"line1"},{"type":"text","text":"line2"}]}
        ]}});
        let r = extract_tool_results(&arr_form);
        assert_eq!(r[0].content, "line1\nline2");
        assert_eq!(r[0].is_error, Some(true));
    }

    #[test]
    fn a_chat_gets_alloys_tools_and_none_of_claude_codes() {
        let bridge = crate::providers::McpBridge {
            base_url: "http://127.0.0.1:1".into(),
            session_id: "s".into(),
            token: "t".into(),
        };
        for mcp in [Some(&bridge), None] {
            let mut cmd = Command::new("claude");
            chat_tools(&mut cmd, mcp);
            let args: Vec<String> = cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            // An allow-list of none, so tools Claude Code adds later stay off.
            let tools = args.iter().position(|a| a == "--tools").expect("--tools");
            assert_eq!(args[tools + 1], "", "{args:?}");
            // And Alloy's tools are listed up front, not behind ToolSearch.
            let search = cmd.as_std().get_envs().find(|(k, _)| *k == "ENABLE_TOOL_SEARCH");
            assert_eq!(search.and_then(|(_, v)| v).and_then(|v| v.to_str()), Some("false"));
            assert_eq!(args.iter().any(|a| a == "mcp__alloy__*"), mcp.is_some(), "{args:?}");
        }
    }

    #[test]
    fn a_chosen_effort_is_passed_and_auto_passes_none() {
        let args = |effort| {
            let mut cmd = Command::new("claude");
            effort_arg(&mut cmd, effort);
            cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>()
        };
        assert_eq!(args(Some("xhigh")), vec!["--effort", "xhigh"]);
        assert!(args(None).is_empty());
    }

    #[test]
    fn disallowed_native_tools_cover_the_dangerous_set() {
        // Regression guard: `Skill` must stay denied so the model uses Alloy's
        // `use_skill` over Claude Code's own skills (which can shell out). Same
        // for the host-access tools.
        for t in [
            "Skill",
            "AskUserQuestion",
            "Workflow",
            "EnterPlanMode",
            "ExitPlanMode",
            "Bash",
            "Read",
            "Write",
            "Edit",
            "WebSearch",
            "CronCreate",
            "CronDelete",
            "CronList",
            "TaskCreate",
            "TaskGet",
            "TaskList",
            "TaskUpdate",
        ] {
            assert!(
                DISALLOWED_NATIVE_TOOLS.contains(&t),
                "{t} must be in the native-tool denylist"
            );
        }
    }

    #[test]
    fn parses_selectable_models_from_control_response() {
        let event = json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": "alloy-list-models",
                "response": {"models": [
                    {"value":"default","resolvedModel":"claude-opus-4-8[1m]","displayName":"Default (recommended)","description":"Opus 4.8 with 1M context"},
                    {"value":"opus[1m]","resolvedModel":"claude-opus-4-8[1m]","displayName":"Opus","description":"Opus 4.8 with 1M context"},
                    {"value":"sonnet","resolvedModel":"claude-sonnet-5","displayName":"Sonnet","description":"Sonnet 5","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"]},
                    {"value":"blocked","resolvedModel":"claude-blocked-1","displayName":"Blocked","description":"Unavailable","disabled":true}
                ]}
            }
        });
        assert_eq!(
            parse_model_control_response(&event).expect("catalog"),
            vec![
                DiscoveredModel {
                    id: "default".into(),
                    name: "Claude Opus 4.8 · default · 1M".into(),
                    context_window: Some(1_000_000),
                    is_default: true,
                    ..Default::default()
                },
                DiscoveredModel {
                    id: "opus[1m]".into(),
                    name: "Claude Opus 4.8 · 1M".into(),
                    context_window: Some(1_000_000),
                    is_default: false,
                    ..Default::default()
                },
                DiscoveredModel {
                    id: "sonnet".into(),
                    name: "Claude Sonnet 5".into(),
                    context_window: Some(200_000),
                    is_default: false,
                    efforts: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into(), "max".into()],
                    // Claude Code names no default level: Auto.
                    default_effort: None,
                },
                DiscoveredModel {
                    id: "opus".into(),
                    name: "Claude Opus 4.8 · latest".into(),
                    context_window: Some(200_000),
                    is_default: false,
                    ..Default::default()
                },
            ]
        );
    }

    #[test]
    fn formats_resolved_claude_model_names() {
        assert_eq!(
            claude_model_display_name("claude-opus-4-8"),
            "Claude Opus 4.8"
        );
        assert_eq!(
            claude_model_display_name("claude-sonnet-5"),
            "Claude Sonnet 5"
        );
        assert_eq!(
            claude_model_display_name("claude-haiku-4-5-20251001"),
            "Claude Haiku 4.5 (2025-10-01)"
        );
    }

    #[test]
    fn resolve_claude_binary_prefers_explicit_config() {
        assert_eq!(
            resolve_claude_binary(Some("/custom/claude")),
            "/custom/claude"
        );
        // Empty config is ignored (falls through to discovery/PATH).
        assert_ne!(resolve_claude_binary(Some("")), "");
    }

    #[test]
    fn partial_deltas_keep_text_and_thinking_separate() {
        let text = json!({"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"hello world"}}});
        assert_eq!(partial_text_delta(&text), Some("hello world"));
        assert_eq!(partial_thinking_delta(&text), None);
        let thinking = json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}});
        assert_eq!(partial_text_delta(&thinking), None);
        assert_eq!(partial_thinking_delta(&thinking), Some("hmm"));
        let start = json!({"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}});
        assert_eq!(partial_text_delta(&start), None);
        assert_eq!(partial_thinking_delta(&start), None);
    }
}
