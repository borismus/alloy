//! Antigravity CLI (`agy`) provider (Google AI Pro / Ultra & Workspace
//! subscriptions).
//!
//! Uses `agy acp --stdio` (Agent Client Protocol JSON-RPC 2.0 over stdio) so
//! calls bill against the user's logged-in Google subscription while providing
//! live model discovery, streaming text & thinking deltas, image attachments,
//! cancellation, and Alloy's per-session `/api/mcp` tool bridge.
//!
//! Security & isolation:
//!   * Each run creates an ephemeral `--gemini-dir` and empty `cwd` so Alloy
//!     never pollutes `~/.gemini/antigravity-cli`, never loads the user's
//!     personal MCP servers/skills/rules, and never exposes the host filesystem.
//!   * Native filesystem/shell/URL tools are denied in both the ephemeral
//!     `settings.json` / `config.json` permission grants AND in the ACP
//!     `session/request_permission` callback (which approves ONLY Alloy's
//!     `call_mcp_tool` calls targeting `ServerName == "alloy"`).
//!   * `GEMINI_API_KEY` and `GOOGLE_API_KEY` are scrubbed from the child env so
//!     `agy` always uses the subscription OAuth login rather than API billing.
//!   * Prompts go to Google's cloud, so this provider is never local (enforced
//!     by `local::provider_is_local`).

use std::collections::HashSet;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::Command;

use crate::config::ProviderConfig;
use crate::providers::{
    fallback_title, sanitize_title, AttachmentData, ChatMessage, DiscoveredModel, McpBridge,
    Provider, ProviderStreamEvent, StreamRequest, StreamResult, Usage,
};
use crate::types::{ToolCall, ToolResult};

/// Default lightweight model used for conversation title generation. Available
/// across all Google AI plans (Free, Plus, Pro, Ultra, Workspace). If an
/// account's catalog renames or hides it, `run_once` falls back to the
/// session's default model.
const TITLE_MODEL: &str = "gemini-4-hydrogen-low";

/// Permission deny rules written into every ephemeral `--gemini-dir` so native
/// filesystem, shell, and network tools cannot bypass Alloy's vault-scoped MCP
/// bridge.
const NATIVE_DENY_RULES: &[&str] = &[
    "read_file(*)",
    "write_file(*)",
    "edit_file(*)",
    "command(*)",
    "read_url(*)",
    "execute_url(*)",
    "read_file(regex:.*)",
    "write_file(regex:.*)",
    "edit_file(regex:.*)",
    "command(regex:.*)",
    "read_url(regex:.*)",
    "execute_url(regex:.*)",
];

/// Well-known absolute install locations for the `agy` binary. A macOS app
/// launched from Finder/Dock does NOT inherit the user's shell PATH, so we
/// resolve to an absolute path when `command` is not explicitly configured.
fn resolve_agy_binary(configured: Option<&str>) -> String {
    if let Some(c) = configured.filter(|c| !c.is_empty()) {
        return c.to_string();
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let candidates = [
        format!("{home}/.local/bin/agy"),
        "/opt/homebrew/bin/agy".to_string(),
        "/usr/local/bin/agy".to_string(),
        format!("{home}/.antigravity/bin/agy"),
        format!("{home}/.npm-global/bin/agy"),
    ];
    for c in candidates {
        if std::path::Path::new(&c).exists() {
            return c;
        }
    }
    "agy".to_string()
}

/// Workspace and `--gemini-dir` for one `agy acp` process. Interactive turns
/// own a fresh ephemeral `--gemini-dir` (cleaned up on drop) so concurrent
/// turns never share SQLite or MCP state. Model discovery reuses a dedicated
/// Alloy-only cache dir so `agy` skips first-run migrations and installation
/// UUID bootstrap on repeated refreshes.
struct IsolatedAgyEnv {
    cwd: tempfile::TempDir,
    gemini_dir_path: std::path::PathBuf,
    _owned_gemini_dir: Option<tempfile::TempDir>,
}

impl IsolatedAgyEnv {
    fn create(has_mcp: bool) -> anyhow::Result<Self> {
        let cwd = tempfile::Builder::new().prefix("alloy-agy-cwd-").tempdir()?;
        let gemini_dir = tempfile::Builder::new()
            .prefix("alloy-agy-gemini-")
            .tempdir()?;
        let gemini_dir_path = gemini_dir.path().to_path_buf();
        write_permission_files(&gemini_dir_path, has_mcp)?;
        Ok(Self {
            cwd,
            gemini_dir_path,
            _owned_gemini_dir: Some(gemini_dir),
        })
    }

    fn create_discovery() -> anyhow::Result<Self> {
        let cwd = tempfile::Builder::new().prefix("alloy-agy-cwd-").tempdir()?;
        let gemini_dir_path = std::env::temp_dir().join("alloy-agy-discovery");
        write_permission_files(&gemini_dir_path, false)?;
        Ok(Self {
            cwd,
            gemini_dir_path,
            _owned_gemini_dir: None,
        })
    }

    fn gemini_dir(&self) -> &std::path::Path {
        &self.gemini_dir_path
    }
}

fn write_permission_files(gemini_dir: &std::path::Path, has_mcp: bool) -> anyhow::Result<()> {
    let permissions = permission_policy_json(has_mcp);

    let app_dir = gemini_dir.join("antigravity-cli");
    std::fs::create_dir_all(&app_dir)?;
    std::fs::write(
        app_dir.join("settings.json"),
        serde_json::to_vec(&json!({ "permissions": permissions }))?,
    )?;

    let cfg_dir = gemini_dir.join("config");
    std::fs::create_dir_all(&cfg_dir)?;
    std::fs::write(
        cfg_dir.join("config.json"),
        serde_json::to_vec(&json!({ "globalPermissionGrants": permissions }))?,
    )?;
    Ok(())
}

fn permission_policy_json(has_mcp: bool) -> Value {
    let allow: Vec<&str> = if has_mcp {
        vec!["mcp(alloy/*)"]
    } else {
        Vec::new()
    };
    json!({
        "allow": allow,
        "deny": NATIVE_DENY_RULES,
    })
}

#[derive(Debug, thiserror::Error)]
#[error("Antigravity isn't signed in on this machine. Run `agy login` here to sign in to your Google account, then try again.")]
pub(crate) struct AgyLoginRejected;

pub struct CliAgyProvider {
    login_rejected: AtomicBool,
    command: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AcpModelEntry {
    model_id: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AcpModelsPayload {
    #[serde(default)]
    available_models: Vec<AcpModelEntry>,
    #[serde(default)]
    current_model_id: Option<String>,
}

impl CliAgyProvider {
    pub fn new(cfg: &ProviderConfig) -> Self {
        Self {
            login_rejected: AtomicBool::new(false),
            command: resolve_agy_binary(cfg.command.as_deref()),
        }
    }

    fn acp_command(&self, env: &IsolatedAgyEnv) -> Command {
        let mut cmd = Command::new(&self.command);
        super::own_process_group(&mut cmd);
        cmd.arg("acp")
            .arg("--stdio")
            .arg("--gemini-dir")
            .arg(env.gemini_dir())
            .arg("--include-default-customizations=false")
            .current_dir(env.cwd.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let home = std::env::var("HOME").unwrap_or_default();
        let existing = std::env::var("PATH").unwrap_or_default();
        cmd.env(
            "PATH",
            format!("/opt/homebrew/bin:/usr/local/bin:{home}/.local/bin:{existing}"),
        );
        // Force Google subscription billing: scrub API keys so `agy` does not
        // switch to Gemini Developer API key auth.
        cmd.env_remove("GEMINI_API_KEY");
        cmd.env_remove("GOOGLE_API_KEY");
        cmd
    }

    /// Ask `agy acp` for the authenticated account's live model catalog via
    /// `initialize` + `session/new`. Metadata-only; does not start a turn.
    pub(crate) async fn discover_models(&self) -> Result<Vec<DiscoveredModel>, String> {
        let env = IsolatedAgyEnv::create_discovery()
            .map_err(|e| format!("failed to create isolated agy env: {e}"))?;
        let mut cmd = self.acp_command(&env);
        cmd.stderr(Stdio::null());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to launch `{}` acp: {e}", self.command))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "agy ACP stdin unavailable".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "agy ACP stdout unavailable".to_string())?;
        let mut lines = BufReader::new(stdout).lines();

        let exchange = async {
            write_rpc(&mut stdin, &initialize_request(1)).await?;
            ensure_rpc_success(read_rpc_response(&mut lines, 1).await?)?;
            write_rpc(
                &mut stdin,
                &session_new_request(2, &env.cwd.path().to_string_lossy(), None, None),
            )
            .await?;
            let resp = ensure_rpc_success(read_rpc_response(&mut lines, 2).await?)?;
            parse_session_new_models(&resp)
        };

        let discovered = match tokio::time::timeout(Duration::from_secs(35), exchange).await {
            Ok(result) => result,
            Err(_) => Err("agy ACP model discovery timed out".to_string()),
        };
        super::kill_tree(&mut child);
        let _ = child.wait().await;
        discovered
    }

    /// Execute one non-streaming text-only turn over ACP (used by title
    /// generation and compaction). No MCP tools are attached.
    async fn run_once(
        &self,
        system: Option<&str>,
        user: &str,
        model: &str,
        allow_model_fallback: bool,
    ) -> Option<String> {
        let env = match IsolatedAgyEnv::create(false) {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!("agy env setup failed: {e}");
                return None;
            }
        };
        let mut child = match self.acp_command(&env).spawn() {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("agy ACP spawn failed ({}): {}", self.command, e);
                return None;
            }
        };
        let mut stdin = child.stdin.take()?;
        let stdout = child.stdout.take()?;
        let stderr_handle = child.stderr.take().map(|mut stderr| {
            tokio::spawn(async move {
                let mut buf = String::new();
                let _ = stderr.read_to_string(&mut buf).await;
                buf
            })
        });
        let mut lines = BufReader::new(stdout).lines();

        let run = async {
            write_rpc(&mut stdin, &initialize_request(1)).await.ok()?;
            ensure_rpc_success(read_rpc_response(&mut lines, 1).await.ok()?)
                .ok()?;

            let sys = compose_system_prompt(system, false);
            write_rpc(
                &mut stdin,
                &session_new_request(2, &env.cwd.path().to_string_lossy(), None, Some(&sys)),
            )
            .await
            .ok()?;
            let sess_resp = ensure_rpc_success(read_rpc_response(&mut lines, 2).await.ok()?).ok()?;
            let session_id = sess_resp
                .pointer("/result/sessionId")
                .and_then(Value::as_str)?
                .to_string();

            if !model.is_empty() && model != "default" {
                write_rpc(&mut stdin, &session_set_model_request(3, &session_id, model))
                    .await
                    .ok()?;
                let set_resp = read_rpc_response(&mut lines, 3).await.ok()?;
                if ensure_rpc_success(set_resp).is_err() && !allow_model_fallback {
                    return None;
                }
            }

            write_rpc(
                &mut stdin,
                &session_prompt_request(4, &session_id, user, &[]),
            )
            .await
            .ok()?;

            let mut content = String::new();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if msg.get("method").is_some() && msg.get("id").is_some() {
                    if msg.get("method").and_then(Value::as_str)
                        == Some("session/request_permission")
                    {
                        let reply = permission_reply(&msg, false);
                        let _ = write_rpc(&mut stdin, &reply).await;
                    }
                    continue;
                }
                if msg.get("method").and_then(Value::as_str) == Some("session/update") {
                    if let Some(text) = extract_message_chunk(&msg) {
                        content.push_str(text);
                    }
                    continue;
                }
                if msg.get("id").and_then(Value::as_u64) == Some(4) {
                    if msg.get("error").is_some() {
                        return None;
                    }
                    break;
                }
            }

            let trimmed = content.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };

        let result = tokio::time::timeout(Duration::from_secs(45), run)
            .await
            .ok()
            .flatten();
        super::kill_tree(&mut child);
        let _ = child.wait().await;
        if result.is_none() {
            if let Some(h) = stderr_handle {
                let err = h.await.unwrap_or_default();
                if !err.trim().is_empty() {
                    tracing::warn!("agy one-shot failed: {}", err.trim());
                }
            }
        }
        result
    }
}

#[async_trait]
impl Provider for CliAgyProvider {
    async fn stream(&self, req: StreamRequest) -> anyhow::Result<StreamResult> {
        let (system, user_text, attachments) = flatten_conversation(&req.messages);
        let has_mcp = req.mcp.is_some();
        let env = IsolatedAgyEnv::create(has_mcp)?;

        let mut child = self.acp_command(&env).spawn().map_err(|e| {
            anyhow::anyhow!(
                "failed to launch the `agy` CLI at `{}`: {}. Install Antigravity CLI (`agy`), \
                 or set `command` on the agy provider in config.yaml to its absolute path \
                 (e.g. ~/.local/bin/agy) — a Finder-launched app doesn't inherit your shell PATH.",
                self.command,
                e
            )
        })?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("agy ACP stdin unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("agy ACP stdout unavailable"))?;
        let stderr_handle = child.stderr.take().map(|mut stderr| {
            tokio::spawn(async move {
                let mut buf = String::new();
                let _ = stderr.read_to_string(&mut buf).await;
                buf
            })
        });
        let mut lines = BufReader::new(stdout).lines();

        let mut cancel = req.cancel;
        if *cancel.borrow() {
            super::kill_tree(&mut child);
            let _ = child.wait().await;
            return Ok(cancelled_result(String::new(), None));
        }

        // 1. Initialize ACP connection.
        write_rpc(&mut stdin, &initialize_request(1))
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        let init_resp = read_rpc_response(&mut lines, 1)
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        if let Err(err) = check_rpc_error(&init_resp) {
            self.record_if_login_error(&err);
            super::kill_tree(&mut child);
            let _ = child.wait().await;
            return Err(err);
        }

        // 2. Open session with Alloy's HTTP MCP bridge (when available) and system prompt.
        let sys_prompt = compose_system_prompt(system.as_deref(), has_mcp);
        write_rpc(
            &mut stdin,
            &session_new_request(
                2,
                &env.cwd.path().to_string_lossy(),
                req.mcp.as_ref(),
                Some(&sys_prompt),
            ),
        )
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
        let sess_resp = read_rpc_response(&mut lines, 2)
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        if let Err(err) = check_rpc_error(&sess_resp) {
            self.record_if_login_error(&err);
            super::kill_tree(&mut child);
            let _ = child.wait().await;
            return Err(err);
        }
        let session_id = sess_resp
            .pointer("/result/sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("agy ACP session/new returned no sessionId"))?
            .to_string();

        // 3. Select the requested model (skip when "default" or empty).
        if !req.model.is_empty() && req.model != "default" {
            write_rpc(
                &mut stdin,
                &session_set_model_request(3, &session_id, &agy_model_id(&req.model, req.effort.as_deref())),
            )
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
            let set_resp = read_rpc_response(&mut lines, 3)
                .await
                .map_err(|e| anyhow::anyhow!(e))?;
            if let Err(err) = check_rpc_error(&set_resp) {
                self.record_if_login_error(&err);
                super::kill_tree(&mut child);
                let _ = child.wait().await;
                return Err(err);
            }
        }

        // 4. Send the prompt and stream updates until id=4 completes.
        write_rpc(
            &mut stdin,
            &session_prompt_request(4, &session_id, &user_text, &attachments),
        )
        .await
        .map_err(|e| anyhow::anyhow!(e))?;

        let mut content = String::new();
        let mut stop_reason = "end_turn".to_string();
        let mut usage: Option<Usage> = None;
        let mut prompt_error: Option<anyhow::Error> = None;
        let mut completed = false;
        let mut seen_tool_uses: HashSet<String> = HashSet::new();
        let mut seen_tool_results: HashSet<String> = HashSet::new();
        let mut cancel_requested = false;
        let mut cancel_watch_open = true;
        let mut cancel_deadline: Option<tokio::time::Instant> = None;

        loop {
            tokio::select! {
                line = lines.next_line() => {
                    match line {
                        Ok(Some(line)) => {
                            if line.trim().is_empty() { continue; }
                            let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };

                            // Server -> client JSON-RPC request (permission check).
                            if msg.get("method").is_some() && msg.get("id").is_some() {
                                if msg.get("method").and_then(Value::as_str) == Some("session/request_permission") {
                                    let reply = permission_reply(&msg, has_mcp);
                                    let _ = write_rpc(&mut stdin, &reply).await;
                                }
                                continue;
                            }

                            // Streaming session/update notifications.
                            if msg.get("method").and_then(Value::as_str) == Some("session/update") {
                                if let Some(thought) = extract_thought_chunk(&msg) {
                                    if !thought.is_empty() {
                                        let _ = req.delta_tx.send(ProviderStreamEvent::Thinking(thought.to_string()));
                                    }
                                }
                                if let Some(text) = extract_message_chunk(&msg) {
                                    if !text.is_empty() {
                                        content.push_str(text);
                                        let _ = req.delta_tx.send(ProviderStreamEvent::Content(text.to_string()));
                                    }
                                }
                                if let Some(call) = extract_alloy_tool_use(&msg) {
                                    if seen_tool_uses.insert(call.id.clone()) {
                                        req.tool_sink.on_tool_use(&call);
                                    }
                                }
                                if let Some(result) = extract_alloy_tool_result(&msg) {
                                    if seen_tool_results.insert(result.tool_use_id.clone()) {
                                        req.tool_sink.on_tool_result(&result);
                                    }
                                }
                                if let Some(u) = extract_update_usage(&msg) {
                                    usage = Some(u);
                                }
                                continue;
                            }

                            // Terminal response to session/prompt (id: 4).
                            if msg.get("id").and_then(Value::as_u64) == Some(4) {
                                completed = true;
                                if let Err(err) = check_rpc_error(&msg) {
                                    prompt_error = Some(err);
                                } else if let Some(res) = msg.get("result") {
                                    if let Some(sr) = res.get("stopReason").and_then(Value::as_str) {
                                        if !sr.is_empty() {
                                            stop_reason = sr.to_string();
                                        }
                                    }
                                    if let Some(u) = parse_usage_obj(res.get("usage")) {
                                        usage = Some(u);
                                    }
                                }
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            tracing::warn!("agy ACP stdout read error: {}", e);
                            break;
                        }
                    }
                }
                changed = cancel.changed(), if cancel_watch_open && !cancel_requested => {
                    match changed {
                        Ok(()) if *cancel.borrow() => {
                            cancel_requested = true;
                            cancel_deadline = Some(tokio::time::Instant::now() + Duration::from_secs(3));
                            let _ = write_rpc(
                                &mut stdin,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "method": "session/cancel",
                                    "params": { "sessionId": session_id }
                                }),
                            ).await;
                        }
                        Ok(()) => {}
                        Err(_) => cancel_watch_open = false,
                    }
                }
                _ = async {
                    tokio::time::sleep_until(cancel_deadline.expect("guarded deadline")).await;
                }, if cancel_deadline.is_some() => {
                    super::kill_tree(&mut child);
                    break;
                }
            }
        }

        super::kill_tree(&mut child);
        let status = child.wait().await.ok();
        let stderr = match stderr_handle {
            Some(handle) => handle.await.unwrap_or_default(),
            None => String::new(),
        };
        let cancelled = cancel_requested || *cancel.borrow() || stop_reason == "cancelled";

        if cancelled {
            return Ok(cancelled_result(content, usage));
        }

        if let Some(err) = prompt_error {
            self.record_if_login_error(&err);
            return Err(err);
        }

        if !completed {
            let detail = stderr.trim();
            if looks_like_login_error(detail) {
                self.login_rejected.store(true, Ordering::Relaxed);
                return Err(AgyLoginRejected.into());
            }
            let reason = if detail.is_empty() {
                status
                    .map(|s| format!("process exited {s}"))
                    .unwrap_or_else(|| "process ended before session/prompt completed".to_string())
            } else {
                detail.to_string()
            };
            anyhow::bail!("agy ACP ended early: {reason}");
        }

        if content.trim().is_empty() {
            let detail = stderr.trim();
            if looks_like_login_error(detail) {
                self.login_rejected.store(true, Ordering::Relaxed);
                return Err(AgyLoginRejected.into());
            }
            anyhow::bail!("agy ACP produced no response");
        }

        self.login_rejected.store(false, Ordering::Relaxed);
        Ok(StreamResult {
            content,
            usage,
            stop_reason,
            tool_calls: Vec::new(),
        })
    }

    fn needs_login(&self) -> bool {
        self.login_rejected.load(Ordering::Relaxed)
    }

    fn title_model(&self, _conversation_model: &str) -> String {
        TITLE_MODEL.to_string()
    }

    async fn generate_title(&self, user_msg: &str, assistant_msg: &str, model: &str) -> String {
        let prompt = format!(
            "Generate a short, descriptive title (3-6 words) for a conversation that started with this exchange. Return ONLY the title, no quotes or punctuation.\n\nUser: {}\n\nAssistant: {}",
            user_msg.chars().take(500).collect::<String>(),
            assistant_msg.chars().take(500).collect::<String>(),
        );
        match self.run_once(None, &prompt, model, true).await {
            Some(text) => sanitize_title(&text, user_msg),
            None => fallback_title(user_msg),
        }
    }

    async fn complete_once(
        &self,
        system: &str,
        user: &str,
        model: &str,
        _max_tokens: u32,
    ) -> Option<String> {
        let sys = (!system.is_empty()).then_some(system);
        self.run_once(sys, user, model, true).await
    }

    /// `agy acp` runs its own agent loop and discovers Alloy's tools over the
    /// HTTP MCP bridge, so Alloy must not attach OpenAI `ToolDefinition`s.
    fn supports_tools(&self, _model: &str) -> bool {
        false
    }

    fn tools_over_mcp(&self) -> bool {
        true
    }

    /// ACP `promptCapabilities.image` is true; base64 images are passed in
    /// `session/prompt` content blocks without granting disk access to the vault.
    fn supports_images(&self, _model: &str) -> bool {
        true
    }

    /// ACP does not accept native PDF content blocks; Alloy strips PDFs and the
    /// composer warns upfront.
    fn supports_pdfs(&self, _model: &str) -> bool {
        false
    }
}

impl CliAgyProvider {
    fn record_if_login_error(&self, err: &anyhow::Error) {
        if err.is::<AgyLoginRejected>() {
            self.login_rejected.store(true, Ordering::Relaxed);
        }
    }
}

fn cancelled_result(content: String, usage: Option<Usage>) -> StreamResult {
    StreamResult {
        content,
        usage,
        stop_reason: "cancelled".to_string(),
        tool_calls: Vec::new(),
    }
}

fn initialize_request(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {},
            "clientInfo": { "name": "alloy", "version": env!("CARGO_PKG_VERSION") },
        }
    })
}

fn session_new_request(
    id: u64,
    cwd: &str,
    mcp: Option<&McpBridge>,
    system_prompt: Option<&str>,
) -> Value {
    let mcp_servers = match mcp {
        Some(m) => json!([{
            "type": "http",
            "name": "alloy",
            "url": format!("{}/api/mcp?session={}&token={}", m.base_url, m.session_id, m.token),
            "headers": [],
        }]),
        None => json!([]),
    };
    let mut params = json!({
        "cwd": cwd,
        "mcpServers": mcp_servers,
    });
    if let Some(sys) = system_prompt.filter(|s| !s.is_empty()) {
        params["_meta"] = json!({
            "antigravity": {
                "systemPrompt": { "append": sys }
            }
        });
    }
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/new",
        "params": params,
    })
}

fn session_set_model_request(id: u64, session_id: &str, model: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/set_model",
        "params": {
            "sessionId": session_id,
            "modelId": model,
        }
    })
}

fn session_prompt_request(
    id: u64,
    session_id: &str,
    text: &str,
    attachments: &[AttachmentData],
) -> Value {
    let mut prompt = vec![json!({ "type": "text", "text": text })];
    for att in attachments {
        if att.is_pdf() {
            continue;
        }
        prompt.push(json!({
            "type": "image",
            "data": att.base64,
            "mimeType": att.mime_type,
        }));
    }
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/prompt",
        "params": {
            "sessionId": session_id,
            "prompt": prompt,
        }
    })
}

fn compose_system_prompt(system: Option<&str>, has_mcp: bool) -> String {
    let boundary = if has_mcp {
        "You are running inside Alloy. Built-in filesystem, terminal, browser, and web tools are disabled — do not attempt to use them. Use only tools provided by the \"alloy\" MCP server when you need to read/write notes, search, or run skills."
    } else {
        "You are running inside Alloy. All tools are disabled — answer directly in text without calling any tools."
    };
    match system.filter(|s| !s.trim().is_empty()) {
        Some(sys) => format!("{sys}\n\n{boundary}"),
        None => boundary.to_string(),
    }
}

/// Build the JSON-RPC response to a `session/request_permission` request.
/// Approves ONLY Alloy's MCP calls (`name == "call_mcp_tool"` and
/// `args.ServerName == "alloy"`) when the bridge is active; rejects everything
/// else so no native host tool can ever execute.
fn permission_reply(req: &Value, has_mcp: bool) -> Value {
    let req_id = req.get("id").cloned().unwrap_or(Value::Null);
    let params = req.get("params").unwrap_or(&Value::Null);
    let tc = params.get("toolCall").unwrap_or(&Value::Null);
    let options = params
        .get("options")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let is_alloy_mcp = has_mcp && is_alloy_mcp_tool_call(tc);
    let preferred_kinds: &[&str] = if is_alloy_mcp {
        &["allow_once", "allow_always"]
    } else {
        &["reject_once", "reject_always"]
    };

    let chosen = preferred_kinds.iter().find_map(|kind| {
        options.iter().find_map(|opt| {
            (opt.get("kind").and_then(Value::as_str) == Some(*kind))
                .then(|| opt.get("optionId").and_then(Value::as_str))
                .flatten()
        })
    });

    let outcome = match chosen {
        Some(option_id) => json!({ "outcome": "selected", "optionId": option_id }),
        None => json!({ "outcome": "cancelled" }),
    };
    json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "result": { "outcome": outcome },
    })
}

fn is_alloy_mcp_tool_call(tc: &Value) -> bool {
    if tc.get("name").and_then(Value::as_str) != Some("call_mcp_tool") {
        return false;
    }
    tc.pointer("/args/ServerName")
        .or_else(|| tc.pointer("/rawInput/ServerName"))
        .and_then(Value::as_str)
        == Some("alloy")
}

fn extract_message_chunk(msg: &Value) -> Option<&str> {
    let update = msg.pointer("/params/update")?;
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("agent_message_chunk") {
        return None;
    }
    update.pointer("/content/text").and_then(Value::as_str)
}

fn extract_thought_chunk(msg: &Value) -> Option<&str> {
    let update = msg.pointer("/params/update")?;
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("agent_thought_chunk") {
        return None;
    }
    update.pointer("/content/text").and_then(Value::as_str)
}

/// Unwrap an Alloy MCP `tool_call` (or `tool_call_update`) into Alloy's own
/// `ToolCall` shape, stripping the `call_mcp_tool` wrapper so tool pills show
/// `read_file`, `web_search`, etc. directly. Non-Alloy tool calls (including
/// `agy`'s internal reads of its own MCP schema cache) are ignored.
fn extract_alloy_tool_use(msg: &Value) -> Option<ToolCall> {
    let update = msg.pointer("/params/update")?;
    let kind = update.get("sessionUpdate").and_then(Value::as_str)?;
    if kind != "tool_call" && kind != "tool_call_update" {
        return None;
    }
    if !is_alloy_mcp_tool_call(update) {
        return None;
    }
    let id = update.get("toolCallId").and_then(Value::as_str)?.to_string();
    let args = update
        .get("args")
        .or_else(|| update.get("rawInput"))
        .unwrap_or(&Value::Null);
    let name = args.get("ToolName").and_then(Value::as_str)?.to_string();
    let input = args
        .get("Arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    Some(ToolCall { id, name, input })
}

fn extract_alloy_tool_result(msg: &Value) -> Option<ToolResult> {
    let update = msg.pointer("/params/update")?;
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("tool_call_update") {
        return None;
    }
    if !is_alloy_mcp_tool_call(update) {
        return None;
    }
    let status = update.get("status").and_then(Value::as_str)?;
    if status != "completed" && status != "failed" {
        return None;
    }
    let tool_use_id = update.get("toolCallId").and_then(Value::as_str)?.to_string();
    let content = extract_tool_output_text(update);
    Some(ToolResult {
        tool_use_id,
        content,
        is_error: Some(status == "failed"),
    })
}

fn extract_tool_output_text(update: &Value) -> String {
    if let Some(s) = update.get("rawOutput").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(items) = update.get("content").and_then(Value::as_array) {
        let parts: Vec<&str> = items
            .iter()
            .filter_map(|item| {
                item.pointer("/content/text")
                    .or_else(|| item.get("text"))
                    .and_then(Value::as_str)
            })
            .collect();
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    update
        .get("rawOutput")
        .filter(|v| !v.is_null())
        .map(Value::to_string)
        .unwrap_or_default()
}

fn extract_update_usage(msg: &Value) -> Option<Usage> {
    let update = msg.pointer("/params/update")?;
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("usage_update") {
        return None;
    }
    parse_usage_obj(update.pointer("/_meta/antigravity/turnUsage"))
}

fn parse_usage_obj(usage: Option<&Value>) -> Option<Usage> {
    let u = usage?;
    let input = u.get("inputTokens").and_then(Value::as_u64).unwrap_or(0)
        + u.get("cachedReadTokens")
            .and_then(Value::as_u64)
            .unwrap_or(0)
        + u.get("cachedWriteTokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
    let output = u.get("outputTokens").and_then(Value::as_u64).unwrap_or(0);
    if input == 0 && output == 0 {
        return None;
    }
    Some(Usage {
        input_tokens: input as u32,
        output_tokens: output as u32,
        response_id: None,
        cost: None, // subscription billing — no per-token API cost
        duration_ms: None,
        connection_retries: 0,
    })
}

fn parse_session_new_models(resp: &Value) -> Result<Vec<DiscoveredModel>, String> {
    let raw = resp
        .pointer("/result/models")
        .cloned()
        .ok_or_else(|| "agy ACP `session/new` returned no `models` catalog".to_string())?;
    let payload: AcpModelsPayload = serde_json::from_value(raw)
        .map_err(|e| format!("could not parse agy ACP model catalog: {e}"))?;
    let models: Vec<DiscoveredModel> = payload
        .available_models
        .into_iter()
        .filter(|entry| !entry.model_id.is_empty())
        .map(|entry| {
            let is_default = payload
                .current_model_id
                .as_deref()
                .is_some_and(|cur| cur == entry.model_id);
            let context_window = Some(assumed_context_window(&entry.model_id));
            DiscoveredModel {
                id: entry.model_id,
                name: entry.name,
                context_window,
                is_default,
                ..Default::default()
            }
        })
        .collect();
    if models.is_empty() {
        Err("agy ACP returned no selectable models".to_string())
    } else {
        Ok(fold_effort_variants(models))
    }
}

/// Effort words Antigravity puts at the end of a model, lowest first, with
/// the spelling its names use ("Gemini Neon (XHigh)").
const AGY_EFFORTS: [(&str, &str); 6] = [
    ("minimal", "Minimal"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "XHigh"),
    ("max", "Max"),
];

/// `gemini-4-neon-xhigh` named "Gemini Neon (XHigh)" is `gemini-4-neon` at
/// `xhigh`. Both the id and the name must say so, so "Orchestrator (Neon)"
/// stays a model of its own.
fn split_effort_variant(model: &DiscoveredModel) -> Option<(&str, &str, &'static str)> {
    AGY_EFFORTS.iter().find_map(|(effort, label)| {
        let id = model.id.strip_suffix(&format!("-{effort}"))?;
        let name = model.name.strip_suffix(&format!(" ({label})"))?;
        Some((id, name, *effort))
    })
}

/// One model per family, its variants as effort levels: four Gemini Neon rows
/// become one Gemini Neon that takes Low to XHigh. Its default is the level of
/// Antigravity's own default model when that is in the family, else High where
/// the family has it, else its highest.
fn fold_effort_variants(models: Vec<DiscoveredModel>) -> Vec<DiscoveredModel> {
    let mut out: Vec<DiscoveredModel> = Vec::new();
    for model in models {
        let Some((family, name, effort)) = split_effort_variant(&model) else {
            out.push(model);
            continue;
        };
        let (family, name) = (family.to_string(), name.to_string());
        let index = match out.iter().position(|m| m.id == family) {
            Some(index) => index,
            None => {
                out.push(DiscoveredModel {
                    id: family,
                    name,
                    context_window: model.context_window,
                    ..Default::default()
                });
                out.len() - 1
            }
        };
        let entry = &mut out[index];
        entry.efforts.push(effort.to_string());
        if model.is_default {
            entry.is_default = true;
            entry.default_effort = Some(effort.to_string());
        }
    }
    let rank = |e: &String| AGY_EFFORTS.iter().position(|(word, _)| word == e);
    for model in &mut out {
        if model.efforts.is_empty() {
            continue;
        }
        model.efforts.sort_by_key(rank);
        model.efforts.dedup();
        if model.default_effort.is_none() {
            model.default_effort = model
                .efforts
                .iter()
                .find(|e| *e == "high")
                .or_else(|| model.efforts.last())
                .cloned();
        }
    }
    out
}

/// The Antigravity model to select: a family at an effort is its variant.
/// A variant id saved before families existed is used as it is.
fn agy_model_id(model: &str, effort: Option<&str>) -> String {
    match effort {
        Some(effort) => format!("{model}-{effort}"),
        None => model.to_string(),
    }
}

fn assumed_context_window(model_id: &str) -> u64 {
    if model_id.starts_with("claude-") {
        200_000
    } else {
        // Antigravity ACP advertises 1,048,576 (`size` in `usage_update`) for
        // Gemini 4 models.
        1_048_576
    }
}

fn check_rpc_error(resp: &Value) -> anyhow::Result<()> {
    if let Some(error) = resp.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| error.to_string());
        if looks_like_login_error(&message) {
            return Err(AgyLoginRejected.into());
        }
        anyhow::bail!("agy ACP error: {message}");
    }
    if resp.get("result").is_none() {
        anyhow::bail!("agy ACP response had no result");
    }
    Ok(())
}

fn ensure_rpc_success(resp: Value) -> Result<Value, String> {
    if let Some(error) = resp.get("error") {
        Err(format!("agy ACP error: {error}"))
    } else if resp.get("result").is_some() {
        Ok(resp)
    } else {
        Err("agy ACP response had no result".to_string())
    }
}

fn looks_like_login_error(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "not authenticated",
        "unauthenticated",
        "authentication required",
        "auth required",
        "login required",
        "not logged in",
        "not signed in",
        "please sign in",
        "run `agy login`",
        "agy login",
        "oauth token expired",
        "invalid_grant",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

async fn write_rpc(stdin: &mut tokio::process::ChildStdin, message: &Value) -> Result<(), String> {
    stdin
        .write_all(format!("{message}\n").as_bytes())
        .await
        .map_err(|e| format!("agy ACP write failed: {e}"))?;
    stdin
        .flush()
        .await
        .map_err(|e| format!("agy ACP write failed: {e}"))
}

async fn read_rpc_response<R: AsyncBufRead + Unpin>(
    lines: &mut Lines<R>,
    id: u64,
) -> Result<Value, String> {
    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|e| format!("agy ACP read failed: {e}"))?
    {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if message.get("method").is_none() && message.get("id").and_then(Value::as_u64) == Some(id) {
            return Ok(message);
        }
    }
    Err(format!("agy ACP closed before RPC {id} completed"))
}

/// Pull out the system prompt, flatten the conversation into one prompt string,
/// and collect image attachments from the latest user turn.
fn flatten_conversation(messages: &[ChatMessage]) -> (Option<String>, String, Vec<AttachmentData>) {
    let mut system = None;
    let mut turns: Vec<&ChatMessage> = Vec::new();
    for m in messages {
        match m {
            ChatMessage::System { content } => system = Some(content.clone()),
            ChatMessage::Tool { .. } => {}
            other => turns.push(other),
        }
    }

    let latest_attachments = turns
        .iter()
        .rev()
        .find_map(|m| match m {
            ChatMessage::User { attachments, .. } if !attachments.is_empty() => Some(
                attachments
                    .iter()
                    .filter(|att| !att.is_pdf())
                    .cloned()
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        })
        .unwrap_or_default();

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CliAdapter, ProviderKind};
    use crate::execution_policy::ExecutionPolicy;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};

    fn test_cfg(command: Option<&str>) -> ProviderConfig {
        ProviderConfig {
            id: "agy-cli".into(),
            kind: ProviderKind::Cli,
            adapter: Some(CliAdapter::Agy),
            base_url: None,
            api_key: String::new(),
            command: command.map(str::to_string),
            oauth_token: None,
            local: None,
        }
    }

    fn write_fake_agy(dir: &std::path::Path, script_body: &str) -> std::path::PathBuf {
        let path = dir.join("fake-agy");
        std::fs::write(&path, format!("#!/bin/sh\n{script_body}\n")).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[derive(Default)]
    struct RecordingSink {
        uses: Mutex<Vec<ToolCall>>,
        results: Mutex<Vec<ToolResult>>,
    }

    impl crate::types::ToolEventSink for RecordingSink {
        fn on_tool_use(&self, call: &ToolCall) {
            self.uses.lock().unwrap().push(call.clone());
        }
        fn on_tool_result(&self, result: &ToolResult) {
            self.results.lock().unwrap().push(result.clone());
        }
    }

    #[test]
    fn binary_resolution_prefers_configured_command() {
        assert_eq!(
            resolve_agy_binary(Some("/custom/bin/agy")),
            "/custom/bin/agy"
        );
    }

    #[test]
    fn isolated_env_writes_deny_all_native_permissions() {
        let env = IsolatedAgyEnv::create(true).unwrap();
        let settings: Value = serde_json::from_slice(
            &std::fs::read(env.gemini_dir().join("antigravity-cli/settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(settings["permissions"]["allow"], json!(["mcp(alloy/*)"]));
        let deny = settings["permissions"]["deny"].as_array().unwrap();
        assert!(deny.iter().any(|v| v == "read_file(regex:.*)"));
        assert!(deny.iter().any(|v| v == "command(regex:.*)"));

        let env_no_mcp = IsolatedAgyEnv::create(false).unwrap();
        let settings_no_mcp: Value = serde_json::from_slice(
            &std::fs::read(
                env_no_mcp
                    .gemini_dir()
                    .join("antigravity-cli/settings.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(settings_no_mcp["permissions"]["allow"], json!([]));
    }

    #[test]
    fn permission_reply_allows_only_alloy_mcp_tools() {
        let alloy_req = json!({
            "jsonrpc": "2.0",
            "id": "perm-1",
            "method": "session/request_permission",
            "params": {
                "toolCall": {
                    "name": "call_mcp_tool",
                    "args": { "ServerName": "alloy", "ToolName": "read_file", "Arguments": {"path": "notes/a.md"} }
                },
                "options": [
                    { "optionId": "allow", "kind": "allow_once" },
                    { "optionId": "deny", "kind": "reject_once" }
                ]
            }
        });
        assert_eq!(
            permission_reply(&alloy_req, true)["result"]["outcome"],
            json!({ "outcome": "selected", "optionId": "allow" })
        );
        // Without an active MCP bridge, even a matching payload is denied.
        assert_eq!(
            permission_reply(&alloy_req, false)["result"]["outcome"],
            json!({ "outcome": "selected", "optionId": "deny" })
        );

        let native_req = json!({
            "jsonrpc": "2.0",
            "id": "perm-2",
            "method": "session/request_permission",
            "params": {
                "toolCall": { "name": "run_command", "args": { "CommandLine": "cat ~/.zshrc" } },
                "options": [
                    { "optionId": "allow", "kind": "allow_once" },
                    { "optionId": "deny", "kind": "reject_once" }
                ]
            }
        });
        assert_eq!(
            permission_reply(&native_req, true)["result"]["outcome"],
            json!({ "outcome": "selected", "optionId": "deny" })
        );

        let foreign_mcp_req = json!({
            "jsonrpc": "2.0",
            "id": "perm-3",
            "method": "session/request_permission",
            "params": {
                "toolCall": {
                    "name": "call_mcp_tool",
                    "args": { "ServerName": "other", "ToolName": "exec" }
                },
                "options": [
                    { "optionId": "allow", "kind": "allow_once" },
                    { "optionId": "deny", "kind": "reject_once" }
                ]
            }
        });
        assert_eq!(
            permission_reply(&foreign_mcp_req, true)["result"]["outcome"],
            json!({ "outcome": "selected", "optionId": "deny" })
        );
    }

    #[test]
    fn parses_real_acp_model_catalog() {
        let resp = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "result": {
                "sessionId": "s-1",
                "models": {
                    "currentModelId": "gemini-4-neon-high",
                    "availableModels": [
                        { "modelId": "gemini-4-neon-high", "name": "Gemini Neon (High)" },
                        { "modelId": "gemini-4-hydrogen-low", "name": "Gemini Hydrogen (Low)" },
                        { "modelId": "claude-sonnet-5-5-high", "name": "Claude Sonnet 5.5 (High)" }
                    ]
                }
            }
        });
        let models = parse_session_new_models(&resp).unwrap();
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].id, "gemini-4-neon");
        assert!(models[0].is_default);
        assert_eq!(models[0].default_effort.as_deref(), Some("high"));
        assert_eq!(models[0].context_window, Some(1_048_576));
        assert!(!models[1].is_default);
        assert_eq!(models[2].id, "claude-sonnet-5-5");
        assert_eq!(models[2].context_window, Some(200_000));
    }

    #[test]
    fn effort_variants_fold_into_one_model_per_family() {
        let variant = |id: &str, name: &str, is_default: bool| DiscoveredModel {
            id: id.into(),
            name: name.into(),
            context_window: Some(1_048_576),
            is_default,
            ..Default::default()
        };
        let models = fold_effort_variants(vec![
            variant("gemini-4-neon-high", "Gemini Neon (High)", false),
            variant("gemini-4-neon-xhigh", "Gemini Neon (XHigh)", true),
            variant("gemini-4-neon-low", "Gemini Neon (Low)", false),
            variant("gemini-4-neon-medium", "Gemini Neon (Medium)", false),
            variant("gemini-4-carbon-medium", "Gemini Carbon (Medium)", false),
            variant("gemini-4-carbon-low", "Gemini Carbon (Low)", false),
            variant("gemini-pro-orchestrator-neon", "Orchestrator (Neon)", false),
            // An effort word in the id alone is not a variant.
            variant("gemini-pro-high", "Gemini Pro", false),
        ]);
        let summary: Vec<_> = models
            .iter()
            .map(|m| (m.id.as_str(), m.name.as_str(), m.efforts.join(","), m.default_effort.clone(), m.is_default))
            .collect();
        assert_eq!(
            summary,
            vec![
                // Antigravity's default model sets its family's default.
                ("gemini-4-neon", "Gemini Neon", "low,medium,high,xhigh".into(), Some("xhigh".into()), true),
                // No High: its highest.
                ("gemini-4-carbon", "Gemini Carbon", "low,medium".into(), Some("medium".into()), false),
                ("gemini-pro-orchestrator-neon", "Orchestrator (Neon)", String::new(), None, false),
                ("gemini-pro-high", "Gemini Pro", String::new(), None, false),
            ]
        );
    }

    #[test]
    fn a_family_at_an_effort_selects_its_variant_and_an_old_variant_id_stays() {
        assert_eq!(agy_model_id("gemini-4-neon", Some("xhigh")), "gemini-4-neon-xhigh");
        assert_eq!(agy_model_id("gemini-4-neon-xhigh", None), "gemini-4-neon-xhigh");
    }

    #[test]
    fn unwraps_alloy_mcp_tool_events_and_ignores_internal_schema_reads() {
        let schema_read = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "c-schema",
                    "name": "read_file",
                    "args": { "Path": "/tmp/alloy-agy-gemini/antigravity-cli/mcp/alloy/read_file.json" }
                }
            }
        });
        assert!(extract_alloy_tool_use(&schema_read).is_none());

        let mcp_call = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "c-1",
                    "name": "call_mcp_tool",
                    "args": {
                        "ServerName": "alloy",
                        "ToolName": "read_file",
                        "Arguments": { "path": "notes/hi.md" }
                    },
                    "status": "in_progress"
                }
            }
        });
        let call = extract_alloy_tool_use(&mcp_call).unwrap();
        assert_eq!(call.id, "c-1");
        assert_eq!(call.name, "read_file");
        assert_eq!(call.input, json!({ "path": "notes/hi.md" }));

        let mcp_done = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "c-1",
                    "name": "call_mcp_tool",
                    "args": { "ServerName": "alloy", "ToolName": "read_file" },
                    "status": "completed",
                    "rawOutput": "note body"
                }
            }
        });
        let result = extract_alloy_tool_result(&mcp_done).unwrap();
        assert_eq!(result.tool_use_id, "c-1");
        assert_eq!(result.content, "note body");
        assert_eq!(result.is_error, Some(false));
    }

    #[test]
    fn flattens_history_and_drops_pdfs_from_prompt_blocks() {
        let messages = vec![
            ChatMessage::System {
                content: "Be concise.".into(),
            },
            ChatMessage::User {
                content: "First".into(),
                attachments: Vec::new(),
            },
            ChatMessage::Assistant {
                content: "Reply".into(),
                tool_calls: Vec::new(),
            },
            ChatMessage::User {
                content: "Second".into(),
                attachments: vec![
                    AttachmentData {
                        mime_type: "image/png".into(),
                        base64: "AAAA".into(),
                        name: None,
                    },
                    AttachmentData {
                        mime_type: "application/pdf".into(),
                        base64: "JVBERi0=".into(),
                        name: Some("doc.pdf".into()),
                    },
                ],
            },
        ];
        let (sys, text, atts) = flatten_conversation(&messages);
        assert_eq!(sys.as_deref(), Some("Be concise."));
        assert_eq!(text, "User: First\n\nAssistant: Reply\n\nUser: Second");
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0].mime_type, "image/png");

        let req = session_prompt_request(4, "s1", &text, &atts);
        let blocks = req.pointer("/params/prompt").unwrap().as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["mimeType"], "image/png");
        assert_eq!(blocks[1]["data"], "AAAA");
    }

    #[tokio::test]
    async fn streams_thinking_text_mcp_tools_and_scrubs_api_keys() {
        let dir = tempfile::tempdir().unwrap();
        let env_log = dir.path().join("env.log");
        let py_path = dir.path().join("fake_agy.py");
        std::fs::write(
            &py_path,
            format!(
                r#"import json, os, sys
with open({env_log:?}, "w") as f:
    f.write("GEMINI=" + os.environ.get("GEMINI_API_KEY", "") + "\n")
    f.write("GOOGLE=" + os.environ.get("GOOGLE_API_KEY", "") + "\n")
for line in sys.stdin:
    msg = json.loads(line)
    rid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"protocolVersion":1}}}}), flush=True)
    elif m == "session/new":
        assert msg["params"]["mcpServers"][0]["name"] == "alloy"
        assert "alloy" in msg["params"]["_meta"]["antigravity"]["systemPrompt"]["append"].lower()
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"sessionId":"sess-1","models":{{"currentModelId":"gemini-4-neon-high","availableModels":[{{"modelId":"gemini-4-neon-high","name":"Gemini Neon (High)"}}]}}}}}}), flush=True)
    elif m == "session/set_model":
        assert msg["params"]["modelId"] == "gemini-4-neon-high"
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{}}}}), flush=True)
    elif m == "session/prompt":
        print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"sess-1","update":{{"sessionUpdate":"agent_thought_chunk","content":{{"type":"text","text":"Checking vault"}}}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"sess-1","update":{{"sessionUpdate":"tool_call","toolCallId":"t1","name":"call_mcp_tool","args":{{"ServerName":"alloy","ToolName":"read_file","Arguments":{{"path":"notes/a.md"}}}},"status":"in_progress"}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","id":"p1","method":"session/request_permission","params":{{"toolCall":{{"name":"call_mcp_tool","args":{{"ServerName":"alloy","ToolName":"read_file"}}}},"options":[{{"optionId":"allow","kind":"allow_once"}},{{"optionId":"deny","kind":"reject_once"}}]}}}}) , flush=True)
    elif rid == "p1":
        assert msg["result"]["outcome"]["optionId"] == "allow"
        print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"sess-1","update":{{"sessionUpdate":"tool_call_update","toolCallId":"t1","name":"call_mcp_tool","args":{{"ServerName":"alloy","ToolName":"read_file"}},"status":"completed","rawOutput":"hello"}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"sess-1","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"Done: "}}}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"sess-1","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"hello"}}}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","id":4,"result":{{"stopReason":"end_turn","usage":{{"inputTokens":100,"cachedReadTokens":50,"outputTokens":12}}}}}}), flush=True)
        break
"#,
                env_log = env_log.to_string_lossy().to_string(),
            ),
        )
        .unwrap();
        let bin = write_fake_agy(
            dir.path(),
            &format!("exec python3 -u {:?}", py_path.to_string_lossy()),
        );
        let provider = CliAgyProvider::new(&test_cfg(Some(&bin.to_string_lossy())));

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let sink = Arc::new(RecordingSink::default());

        let result = provider
            .stream(StreamRequest {
                messages: vec![ChatMessage::User {
                    content: "Read a.md".into(),
                    attachments: Vec::new(),
                }],
                model: "gemini-4-neon-high".into(),
                effort: None,
                tools: Vec::new(),
                delta_tx: tx,
                cancel: cancel_rx,
                retry_connect: false,
                tool_sink: sink.clone(),
                mcp: Some(McpBridge {
                    base_url: "http://127.0.0.1:3030".into(),
                    session_id: "s1".into(),
                    token: "tok".into(),
                }),
                execution_policy: ExecutionPolicy::interactive(),
            })
            .await
            .unwrap();

        assert_eq!(result.content, "Done: hello");
        assert_eq!(result.stop_reason, "end_turn");
        let usage = result.usage.unwrap();
        assert_eq!(usage.input_tokens, 150);
        assert_eq!(usage.output_tokens, 12);
        assert!(usage.cost.is_none());

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        assert_eq!(
            events,
            vec![
                ProviderStreamEvent::Thinking("Checking vault".into()),
                ProviderStreamEvent::Content("Done: ".into()),
                ProviderStreamEvent::Content("hello".into()),
            ]
        );
        assert_eq!(sink.uses.lock().unwrap().len(), 1);
        assert_eq!(sink.uses.lock().unwrap()[0].name, "read_file");
        assert_eq!(sink.results.lock().unwrap().len(), 1);
        assert_eq!(sink.results.lock().unwrap()[0].content, "hello");

        let env_dump = std::fs::read_to_string(&env_log).unwrap();
        assert_eq!(env_dump, "GEMINI=\nGOOGLE=\n");
    }

    #[tokio::test]
    async fn marks_needs_login_on_authentication_error() {
        let dir = tempfile::tempdir().unwrap();
        let script = r#"python3 -u -c '
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    rid = msg.get("id")
    if msg.get("method") == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"protocolVersion":1}}), flush=True)
    elif msg.get("method") == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":rid,"error":{"code":-32000,"message":"Authentication required: please run `agy login`"}}), flush=True)
        break
'"#;
        let bin = write_fake_agy(dir.path(), script);
        let provider = CliAgyProvider::new(&test_cfg(Some(&bin.to_string_lossy())));
        assert!(!provider.needs_login());

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let err = provider
            .stream(StreamRequest {
                messages: vec![ChatMessage::User {
                    content: "hi".into(),
                    attachments: Vec::new(),
                }],
                model: "default".into(),
                effort: None,
                tools: Vec::new(),
                delta_tx: tx,
                cancel: cancel_rx,
                retry_connect: false,
                tool_sink: Arc::new(RecordingSink::default()),
                mcp: None,
                execution_policy: ExecutionPolicy::interactive(),
            })
            .await
            .unwrap_err();

        assert!(err.is::<AgyLoginRejected>());
        assert!(provider.needs_login());
    }

    #[tokio::test]
    async fn discovers_models_and_generates_title_via_fake_acp() {
        let dir = tempfile::tempdir().unwrap();
        let script = r#"python3 -u -c '
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    rid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"protocolVersion":1}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"sessionId":"s1","models":{"currentModelId":"gemini-4-neon-high","availableModels":[{"modelId":"gemini-4-neon-high","name":"Gemini Neon (High)"},{"modelId":"gemini-4-hydrogen-low","name":"Gemini Hydrogen (Low)"}]}}}), flush=True)
    elif m == "session/set_model":
        print(json.dumps({"jsonrpc":"2.0","id":rid,"result":{}}), flush=True)
    elif m == "session/prompt":
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Google Subscription Setup"}}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"stopReason":"end_turn"}}), flush=True)
        break
'"#;
        let bin = write_fake_agy(dir.path(), script);
        let provider = CliAgyProvider::new(&test_cfg(Some(&bin.to_string_lossy())));

        let models = provider.discover_models().await.unwrap();
        assert_eq!(models.len(), 2);
        assert!(models[0].is_default);

        let title = provider
            .generate_title("how do I add agy?", "Use ACP.", "gemini-4-hydrogen-low")
            .await;
        assert_eq!(title, "Google Subscription Setup");
    }
}
