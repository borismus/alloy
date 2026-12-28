//! Streaming session manager.
//!
//! Mirrors the design in [server/streaming.ts](server/streaming.ts):
//! - Each `start_session` spawns a background task that runs the model stream.
//! - Chunks fan out to SSE subscribers via a tokio broadcast channel.
//! - Late subscribers get a `replay` event with the accumulated content first.
//! - Completed sessions stick around for `SESSION_TTL` so reload-after-finish
//!   reconnects can still pull the final result.
//!
//! In M4+, the actual model interaction goes through `tool_loop::execute_with_tools`
//! so the loop iterates on `tool_use` stop reasons and dispatches builtin tools.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, watch};

use crate::compaction::{self, CompactionSettings, NewCompacted};
use crate::execution_policy::ExecutionPolicy;
use crate::routes::models::ModelCache;
use crate::tool_loop::{execute_with_tools, LoopRequest};
use crate::tools::{ToolContext, ToolRegistry};
use crate::types::{ToolCall, ToolDefinition, ToolEventSink, ToolResult};
use crate::{
    providers::{
        McpBridge, ProviderRegistry, ProviderStreamEvent, StreamResult, Usage, WireMessage,
    },
    vault::Vault,
    vault_writer::{self, AssistantWrite, PersistedToolUse},
};

const SESSION_TTL: Duration = Duration::from_secs(5 * 60);
const BROADCAST_CAP: usize = 256;
const MAX_THINKING_BYTES: usize = 128 * 1024;
const THINKING_TRUNCATED_MARKER: &str = "[earlier thinking truncated]\n";

/// How long a turn may go without a sign of progress (text, thinking, a tool
/// call or a tool result) before it fails. A turn that keeps producing is never
/// cut off. Without this a model whose CLI stops answering holds the turn, and
/// any update waiting for the app to be idle, forever (observed: a Codex task
/// that hung for eight hours).
const SILENCE_LIMIT: Duration = Duration::from_secs(10 * 60);

/// A VM turn has none: it ends itself at `workspace::TURN_LIMIT`, and must,
/// because ending it there is what shuts the VM down and removes its links.
/// Dropping it from out here would skip that and leave the VM running.
fn silence_limit(in_vm: bool) -> Option<Duration> {
    (!in_vm).then_some(SILENCE_LIMIT)
}

/// When the turn last showed progress.
#[derive(Clone)]
struct Activity(Arc<Mutex<tokio::time::Instant>>);

impl Activity {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(tokio::time::Instant::now())))
    }

    fn touch(&self) {
        *self.0.lock().unwrap() = tokio::time::Instant::now();
    }

    /// Resolves once nothing has happened for `limit`.
    async fn silent_for(&self, limit: Duration) {
        loop {
            let deadline = *self.0.lock().unwrap() + limit;
            if tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep_until(deadline).await;
        }
    }
}

fn silence_error(model: &str, limit: Duration) -> String {
    format!(
        "{model} sent nothing for {} minutes, so Alloy stopped this turn.",
        limit.as_secs() / 60
    )
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    Streaming,
    Complete,
    Error,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    #[serde(rename = "sessionId")]
    pub session_id: String,
    #[serde(rename = "conversationId")]
    pub conversation_id: String,
    pub status: SessionStatus,
}

pub struct SessionInner {
    pub conversation_id: String,
    pub assistant_message_id: String,
    pub status: SessionStatus,
    pub full_content: String,
    /// Provider-supplied reasoning, kept only in the in-memory session buffer.
    /// It is replayable while the session lives but never enters StreamResult
    /// or vault persistence.
    pub full_thinking: String,
    /// The thinking a failed turn produced, moved out of `full_thinking` when
    /// the session errors so programmatic callers (scheduled tasks, which
    /// persist nothing themselves) can keep it as salvage. Never replayed.
    pub failed_reasoning: Option<String>,
    pub failure_kind: Option<&'static str>,
    pub started_at_ms: i64,
    pub thinking_duration_ms: Option<u64>,
    pub final_result: Option<StreamResult>,
    pub final_title: Option<String>,
    pub error_message: Option<String>,
    /// Whether the backend atomically persisted the conversation error before
    /// notifying clients. Prevents the frontend from racing it with a rewrite.
    pub error_persisted: bool,
    /// Tool calls/results observed during this session — replayed to late
    /// subscribers along with the accumulated text content.
    pub tool_history: Vec<ToolHistoryEntry>,
    /// Per-session secret the `/api/mcp` endpoint checks before executing tools
    /// on this session's behalf (used by the Claude Code MCP bridge).
    pub mcp_token: String,
    /// Internal limits for this turn. Kept with the session so providers that
    /// own their tool loop and call back over MCP inherit task-specific limits.
    pub execution_policy: ExecutionPolicy,
    /// Set when any tool call this turn read local-only material. Lives on the
    /// session so both the success and failure persistence paths mark the
    /// conversation from the same signal.
    pub private_read: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set for a turn that may start background threads, so the MCP bridge
    /// offers and runs `spawn_thread` exactly when the tool loop would.
    pub thread: Option<crate::threads::ThreadCaller>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum ToolHistoryEntry {
    Use {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    Result {
        tool_use_id: String,
        content: String,
        is_error: bool,
    },
}

/// Broadcast events fanned out to SSE subscribers.
#[derive(Debug, Clone)]
pub enum SessionEvent {
    Chunk(String),
    Thinking(String),
    ThinkingDone(u64),
    Title(String),
    ToolUse(ToolCall),
    ToolResult(ToolResult),
    Complete {
        content: String,
        usage: Option<Usage>,
        stop_reason: String,
    },
    Error {
        message: String,
        persisted: bool,
    },
}

pub struct Session {
    pub inner: Mutex<SessionInner>,
    pub tx: broadcast::Sender<SessionEvent>,
    pub cancel: watch::Sender<bool>,
}

impl Session {
    pub fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.tx.subscribe()
    }
}

/// The tools offered to a turn. `spawn_thread` only where the turn may start
/// threads (an ordinary chat, not a thread itself or a scheduled task), with
/// the models it may choose spelled out for the caller's model.
pub(crate) async fn tools_for_stream(
    provider_supports_tools: bool,
    registry: &ToolRegistry,
    thread: Option<&crate::threads::ThreadCaller>,
) -> Vec<ToolDefinition> {
    if !provider_supports_tools {
        return Vec::new();
    }
    match thread {
        Some(caller) => crate::threads::chat_tools(registry, &caller.parent_model).await,
        None => {
            let mut tools = crate::types::builtin_tools();
            tools.retain(|tool| tool.name != "spawn_thread" && tool.name != crate::workspace::TOOL);
            tools
        }
    }
}

fn append_bounded_thinking(buffer: &mut String, delta: &str) {
    buffer.push_str(delta);
    if buffer.len() <= MAX_THINKING_BYTES {
        return;
    }
    let keep = MAX_THINKING_BYTES.saturating_sub(THINKING_TRUNCATED_MARKER.len());
    let mut start = buffer.len().saturating_sub(keep);
    while start < buffer.len() && !buffer.is_char_boundary(start) {
        start += 1;
    }
    let tail = buffer[start..].to_string();
    buffer.clear();
    buffer.push_str(THINKING_TRUNCATED_MARKER);
    buffer.push_str(&tail);
}

#[derive(Clone, Default)]
pub struct SessionRegistry {
    sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
}

impl SessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, id: &str) -> Option<Arc<Session>> {
        self.sessions.lock().unwrap().get(id).cloned()
    }

    pub fn active(&self) -> Vec<SessionInfo> {
        self.sessions
            .lock()
            .unwrap()
            .iter()
            .map(|(id, s)| {
                let inner = s.inner.lock().unwrap();
                SessionInfo {
                    session_id: id.clone(),
                    conversation_id: inner.conversation_id.clone(),
                    status: inner.status.clone(),
                }
            })
            .collect()
    }

    /// Whether a turn is being produced in this conversation right now.
    pub fn is_streaming(&self, conversation_id: &str) -> bool {
        self.sessions.lock().unwrap().values().any(|s| {
            let inner = s.inner.lock().unwrap();
            inner.status == SessionStatus::Streaming && inner.conversation_id == conversation_id
        })
    }

    /// Sessions actively producing a turn. Completed and failed sessions are
    /// deliberately retained for `SESSION_TTL` so a reconnect can replay them,
    /// so counting the map would report a quiet server as busy for minutes.
    pub fn streaming_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.inner.lock().unwrap().status == SessionStatus::Streaming)
            .count()
    }

    fn insert(&self, id: String, session: Arc<Session>) {
        self.sessions.lock().unwrap().insert(id, session);
    }

    /// Register a minimal streaming session for tests (e.g. the MCP auth check).
    #[cfg(test)]
    pub(crate) fn insert_test_session(
        &self,
        id: &str,
        conversation_id: &str,
        message_id: &str,
        mcp_token: &str,
    ) {
        let (tx, _) = broadcast::channel::<SessionEvent>(BROADCAST_CAP);
        let (cancel, _) = watch::channel(false);
        let session = Arc::new(Session {
            inner: Mutex::new(SessionInner {
                conversation_id: conversation_id.into(),
                assistant_message_id: message_id.into(),
                status: SessionStatus::Streaming,
                full_content: String::new(),
                full_thinking: String::new(),
                failed_reasoning: None,
                failure_kind: None,
                started_at_ms: chrono::Utc::now().timestamp_millis(),
                thinking_duration_ms: None,
                final_result: None,
                final_title: None,
                error_message: None,
                error_persisted: false,
                tool_history: Vec::new(),
                private_read: Default::default(),
                mcp_token: mcp_token.into(),
                execution_policy: ExecutionPolicy::interactive(),
                thread: None,
            }),
            tx,
            cancel,
        });
        self.insert(id.into(), session);
    }

    fn schedule_cleanup(&self, id: String) {
        let registry = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(SESSION_TTL).await;
            let mut map = registry.sessions.lock().unwrap();
            if let Some(s) = map.get(&id) {
                let status = s.inner.lock().unwrap().status.clone();
                if status != SessionStatus::Streaming {
                    map.remove(&id);
                    tracing::info!("session {} cleaned up", id);
                }
            }
        });
    }
}

#[derive(Debug, Deserialize)]
pub struct StartParams {
    #[serde(rename = "sessionId")]
    pub session_id: String,
    #[serde(rename = "conversationId")]
    pub conversation_id: String,
    #[serde(rename = "assistantMessageId", default)]
    pub assistant_message_id: Option<String>,
    pub model: String,
    /// The effort level chosen for this conversation or task, if any.
    #[serde(default)]
    pub effort: Option<String>,
    pub messages: Vec<WireMessage>,
    #[serde(rename = "systemPrompt", default)]
    pub system_prompt: Option<String>,
    #[serde(rename = "isFirstMessage", default)]
    pub is_first_message: bool,
    #[serde(rename = "userMessageContent", default)]
    pub user_message_content: String,
    /// Name of a vault skill the user explicitly invoked for this turn (via a
    /// `/skill_name` slash command). Its instructions are appended to the system
    /// prompt; unknown/missing skills are ignored.
    #[serde(rename = "invokeSkill", default)]
    pub invoke_skill: Option<String>,
    /// Skip appending the assistant message to a conversation YAML.
    /// Used by scheduled tasks (whose results live in `tasks/*.yaml`, not
    /// `conversations/*.yaml`) and other programmatic callers that
    /// don't have a conversation file at all.
    #[serde(rename = "skipPersist", default)]
    pub skip_persist: bool,
    /// Internal execution policy. HTTP clients cannot opt ordinary chats into
    /// delayed retries; scheduled-task execution sets this after construction.
    #[serde(skip)]
    pub retry_connect: bool,
    /// Internal turn limits. `serde(skip)` is a trust boundary: request bodies
    /// cannot opt ordinary chat into the more expensive unattended-task policy.
    #[serde(skip)]
    pub execution_policy: ExecutionPolicy,
    /// Lets this turn start background threads. Set by the chat route only, so
    /// threads, scheduled tasks and other programmatic turns cannot.
    #[serde(skip)]
    pub threads: Option<Arc<crate::threads::ThreadRuntime>>,
    /// Treat the model as cloud whatever it is: a thread started by a cloud
    /// conversation never gets more access than the conversation that asked.
    #[serde(skip)]
    pub cloud_trust_only: bool,
}

/// Start a new streaming session. Returns the registered session immediately;
/// the stream runs in the background.
#[allow(clippy::too_many_arguments)]
pub fn start_session(
    registry: &SessionRegistry,
    providers: ProviderRegistry,
    vault: Arc<Vault>,
    tools: Arc<ToolRegistry>,
    model_cache: Arc<ModelCache>,
    compaction: CompactionSettings,
    self_base_url: Option<String>,
    params: StartParams,
) -> anyhow::Result<Arc<Session>> {
    // Idempotency: if the session id already exists, return it.
    if let Some(existing) = registry.get(&params.session_id) {
        return Ok(existing);
    }

    let (tx, _) = broadcast::channel::<SessionEvent>(BROADCAST_CAP);
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let assistant_message_id = params
        .assistant_message_id
        .clone()
        .unwrap_or_else(|| format!("msg-{}", chrono::Utc::now().timestamp_millis()));

    let session = Arc::new(Session {
        inner: Mutex::new(SessionInner {
            conversation_id: params.conversation_id.clone(),
            assistant_message_id: assistant_message_id.clone(),
            status: SessionStatus::Streaming,
            full_content: String::new(),
            full_thinking: String::new(),
            failed_reasoning: None,
            failure_kind: None,
            started_at_ms: chrono::Utc::now().timestamp_millis(),
            thinking_duration_ms: None,
            final_result: None,
            final_title: None,
            error_message: None,
            error_persisted: false,
            tool_history: Vec::new(),
            private_read: Default::default(),
            mcp_token: uuid::Uuid::new_v4().to_string(),
            execution_policy: params.execution_policy,
            thread: params.threads.clone().map(|runtime| crate::threads::ThreadCaller {
                runtime,
                parent_model: params.model.clone(),
            }),
        }),
        tx: tx.clone(),
        cancel: cancel_tx,
    });
    registry.insert(params.session_id.clone(), session.clone());

    // Spawn the background streamer.
    let session_for_task = session.clone();
    let registry_clone = registry.clone();
    let session_id = params.session_id.clone();
    tokio::spawn(async move {
        run_stream(
            session_for_task,
            providers,
            vault,
            tools,
            model_cache,
            compaction,
            self_base_url,
            params,
            cancel_rx,
        )
        .await;
        registry_clone.schedule_cleanup(session_id);
    });

    Ok(session)
}

#[allow(clippy::too_many_arguments)]
async fn run_stream(
    session: Arc<Session>,
    providers: ProviderRegistry,
    vault: Arc<Vault>,
    tools: Arc<ToolRegistry>,
    model_cache: Arc<ModelCache>,
    compaction: CompactionSettings,
    self_base_url: Option<String>,
    params: StartParams,
    cancel: watch::Receiver<bool>,
) {
    let (provider, upstream_model) = match providers.resolve(&params.model) {
        Ok(r) => r,
        Err(msg) => {
            let persisted = persist_conversation_error(&session, &vault, &params, &msg, None).await;
            mark_error(&session, msg, persisted, None);
            return;
        }
    };
    let upstream_model = upstream_model.to_string();
    // A workspace's turns run in its VM, never on this machine.
    let mut in_vm = false;
    let provider = if params.skip_persist {
        provider
    } else {
        match crate::workspace::provider_for(&vault, &tools, &params.conversation_id, &params.model).await {
            Ok(Some(workspace)) => {
                in_vm = true;
                workspace
            }
            Ok(None) => provider,
            Err(msg) => {
                let persisted = persist_conversation_error(&session, &vault, &params, &msg, None).await;
                mark_error(&session, msg, persisted, None);
                return;
            }
        }
    };

    let (delta_tx, mut delta_rx) = mpsc::unbounded_channel::<ProviderStreamEvent>();

    // Keep visible content and provider-supplied thinking on separate channels.
    // Thinking is bounded and replayable but never copied into the final result.
    let activity = Activity::new();
    let session_pump = session.clone();
    let pump_activity = activity.clone();
    let pump = tokio::spawn(async move {
        while let Some(delta) = delta_rx.recv().await {
            pump_activity.touch();
            match delta {
                ProviderStreamEvent::Thinking(text) => {
                    {
                        let mut inner = session_pump.inner.lock().unwrap();
                        append_bounded_thinking(&mut inner.full_thinking, &text);
                    }
                    let _ = session_pump.tx.send(SessionEvent::Thinking(text));
                }
                ProviderStreamEvent::Content(text) => {
                    let thinking_done = {
                        let mut inner = session_pump.inner.lock().unwrap();
                        let done =
                            if !text.trim().is_empty() && inner.thinking_duration_ms.is_none() {
                                let elapsed =
                                    chrono::Utc::now().timestamp_millis() - inner.started_at_ms;
                                let duration = elapsed.max(0) as u64;
                                inner.thinking_duration_ms = Some(duration);
                                Some(duration)
                            } else {
                                None
                            };
                        inner.full_content.push_str(&text);
                        done
                    };
                    if let Some(duration) = thinking_done {
                        let _ = session_pump.tx.send(SessionEvent::ThinkingDone(duration));
                    }
                    let _ = session_pump.tx.send(SessionEvent::Chunk(text));
                }
            }
        }
    });

    // Sink that forwards tool events through the broadcast channel and also
    // appends them to the session's tool_history for late-subscriber replay.
    let sink: Arc<dyn ToolEventSink> = Arc::new(SessionToolSink {
        session: session.clone(),
        activity: activity.clone(),
    });

    // Explicit `/skill_name` invocation: append the skill's instructions to this
    // turn's system prompt (the backend owns the vault skills — same source as
    // the `use_skill` tool). Unknown/missing skills are ignored.
    let system_prompt = apply_invoked_skill(
        params.system_prompt.clone(),
        params.invoke_skill.as_deref(),
        &tools.skills,
    );
    // Local models get read access to the private mounts — tell them the mounts
    // exist (external absolute paths aren't otherwise discoverable). Gated on
    // local-ness so cloud models never learn these directories exist.
    // What the model may reach: a local model's access, unless it runs a
    // thread for a cloud conversation. Its output budget still follows what it
    // really is.
    let runs_locally = crate::local::model_is_local(&tools.config, &params.model);
    let model_is_local = runs_locally && !params.cloud_trust_only;
    let system_prompt = apply_private_dirs_hint(system_prompt, &tools.config, model_is_local);
    // Say what Alloy's tools are for. The model may see little more than
    // their names, which don't say that Alloy can give it a computer.
    let caller = session.inner.lock().unwrap().thread.clone();
    let sees_tools = provider.supports_tools(&upstream_model)
        || (provider.tools_over_mcp() && self_base_url.is_some());
    let seen_tools = if sees_tools {
        tools_for_stream(true, &tools, caller.as_ref()).await
    } else {
        Vec::new()
    };
    let repos = vm_thread_repos(&tools.config, &seen_tools).await;
    let system_prompt = apply_tools_section(system_prompt, &seen_tools, &repos);
    // Strip the leading `/skill_name` token from the user message before it
    // reaches the provider — otherwise the Claude Code CLI treats it as one of
    // its own slash commands ("Unknown command: /skill_name"). The skill is
    // already applied via the system prompt; the frontend keeps the original
    // text for display.
    let messages = strip_invocation_prefix(params.messages.clone(), params.invoke_skill.as_deref());

    // Compaction: build the send view (folding older turns into a summary when
    // over budget). Returns the messages to send plus an optional summary to
    // persist at completion. Never compact when there's no conversation file to
    // persist into (skip_persist) — but the in-memory send view is still built.
    // Discover the selected provider on demand. Scheduled tasks can run before
    // any browser has requested `/api/models`, so context safety must not rely
    // on that route having populated the cache as a side effect.
    let cw = model_cache
        .context_window_for_or_discover(&params.model, &tools.config)
        .await;
    // Checked against the model's own levels, so a stale or foreign value is
    // dropped rather than handed to a CLI; unset falls to the model's default.
    let effort = model_cache
        .effort_for_or_discover(&params.model, params.effort.as_deref(), &tools.config)
        .await;
    let prepared = compaction::prepare(
        &messages,
        system_prompt.as_deref(),
        Some(vault.as_ref()),
        provider.as_ref(),
        &upstream_model,
        cw,
        &compaction,
    )
    .await;
    let mut messages = prepared.send;
    // PDFs attached earlier in the conversation may have been sent to a model
    // that reads them; drop them for one that can't rather than fail upstream.
    if !provider.supports_pdfs(&upstream_model) {
        crate::providers::strip_pdfs(&mut messages);
    }
    // Only persist a freshly-generated compacted message when we own a
    // conversation file (scheduled tasks and AI edits use skip_persist and ephemeral
    // histories).
    let new_compacted: Option<NewCompacted> = if params.skip_persist {
        None
    } else {
        prepared.new_compacted
    };

    // MCP bridge for the Claude Code provider: lets it call Alloy's built-in
    // tools (via /api/mcp) instead of Claude Code's native tools. Only built
    // when we know our own URL; ignored by every other provider.
    let mcp = self_base_url.map(|base_url| McpBridge {
        base_url,
        session_id: params.session_id.clone(),
        token: session.inner.lock().unwrap().mcp_token.clone(),
    });

    let execution_policy = params.execution_policy.for_locality(runs_locally);
    // One lock: two `lock()` calls inside the struct literal below would
    // deadlock, because the first guard is a temporary that lives until the end
    // of the statement and std's Mutex is not reentrant.
    let (assistant_message_id, private_read, thread) = {
        let inner = session.inner.lock().unwrap();
        (
            inner.assistant_message_id.clone(),
            inner.private_read.clone(),
            inner.thread.clone(),
        )
    };
    // The history sent with this turn is part of its context. If an earlier
    // turn already marked the conversation private, this turn carries that
    // material even if it reads nothing new, so start it tainted: a note it
    // writes must be marked too. (Observed: turn 1 read private notes, turn 2
    // wrote a summary note that went out unmarked.)
    if !params.skip_persist && conversation_is_private(&vault, &params.conversation_id).await {
        private_read.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let offered_tools =
        tools_for_stream(provider.supports_tools(&upstream_model), &tools, thread.as_ref()).await;
    let loop_req = LoopRequest {
        provider: provider.clone(),
        model: upstream_model.clone(),
        effort,
        messages,
        tools: offered_tools,
        delta_tx,
        cancel: cancel.clone(),
        retry_connect: params.retry_connect,
        tool_ctx: ToolContext {
            message_id: Some(assistant_message_id),
            conversation_id: Some(format!("conversations/{}", params.conversation_id)),
            thread,
            model_is_local,
            execution_policy,
            memory_read_this_turn: Default::default(),
            private_read_this_turn: private_read,
        },
        mcp,
        context_window: cw,
        execution_policy,
    };

    let started = std::time::Instant::now();
    // Dropping the turn on silence also ends a CLI provider's process: each is
    // spawned with `kill_on_drop`.
    let limit = silence_limit(in_vm);
    // Preparing the turn (compaction may call the model) doesn't count.
    activity.touch();
    let silence = async {
        match limit {
            Some(limit) => activity.silent_for(limit).await,
            None => std::future::pending().await,
        }
    };
    let result = tokio::select! {
        result = execute_with_tools(loop_req, tools, sink) => result,
        _ = silence => {
            let limit = limit.expect("only a limit ends a turn for silence");
            tracing::warn!(model = %params.model, minutes = limit.as_secs() / 60, "turn went silent; stopping it");
            Err(anyhow::anyhow!(silence_error(&params.model, limit)))
        }
    };
    let duration_ms = started.elapsed().as_millis() as u64;
    let _ = pump.await;

    match result {
        Ok(mut stream_result) => {
            // Compute USD cost from cached pricing (sourced from OpenRouter's
            // /models endpoint via ModelCache). If the model isn't in the
            // cache yet — first conversation before /api/models ran — cost
            // stays unset. Also stamp the wall-clock turn duration.
            if let Some(usage) = stream_result.usage.as_mut() {
                if let Some((in_per_m, out_per_m)) = model_cache.pricing_for(&params.model) {
                    let cost = (usage.input_tokens as f64 * in_per_m
                        + usage.output_tokens as f64 * out_per_m)
                        / 1_000_000.0;
                    usage.cost = Some(cost);
                }
                usage.duration_ms = Some(duration_ms);
            }

            if !params.skip_persist {
                let (assistant_message_id, tool_use, contains_private, partial_reasoning) = {
                    let inner = session.inner.lock().unwrap();
                    // A stopped turn is unfinished work like a failed one, so it
                    // keeps its reasoning too. Read the session's own stop flag:
                    // providers don't agree on a stop reason for it.
                    let stopped = *cancel.borrow();
                    (
                        inner.assistant_message_id.clone(),
                        collect_tool_uses(&inner.tool_history),
                        inner.private_read.load(std::sync::atomic::Ordering::Relaxed),
                        Some(inner.full_thinking.clone())
                            .filter(|t| stopped && !t.trim().is_empty()),
                    )
                };
                let write = AssistantWrite {
                    conversation_id: params.conversation_id.clone(),
                    assistant_message_id,
                    content: stream_result.content.clone(),
                    error: None,
                    failure_kind: None,
                    partial_reasoning,
                    incomplete_reason: incomplete_reason(&stream_result.stop_reason),
                    usage: stream_result.usage.clone(),
                    compacted: new_compacted,
                    tool_use,
                    contains_private,
                };
                if let Err(e) = vault_writer::append_assistant_message(&vault, write).await {
                    tracing::warn!("failed to append assistant message: {}", e);
                }
            }

            // Title generation for first messages — skip when not persisting
            // (programmatic callers don't have a conversation file to rename).
            let mut maybe_title = None;
            if !params.skip_persist
                && params.is_first_message
                && !stream_result.content.trim().is_empty()
            {
                let title_model = provider.title_model(&upstream_model);
                let title = provider
                    .generate_title(
                        &params.user_message_content,
                        &stream_result.content,
                        &title_model,
                    )
                    .await;
                if !title.is_empty() {
                    if let Err(e) =
                        vault_writer::update_title(&vault, &params.conversation_id, &title).await
                    {
                        tracing::warn!("failed to update title: {}", e);
                    }
                    let _ = session.tx.send(SessionEvent::Title(title.clone()));
                    maybe_title = Some(title);
                }
            }

            let summary = turn_summary(
                "complete",
                &params,
                &session,
                &stream_result.stop_reason,
                &stream_result.content,
                stream_result.usage.as_ref(),
                duration_ms,
            );
            summary.record();
            summary.record_error(vault.root(), &params.conversation_id, None);

            {
                let mut inner = session.inner.lock().unwrap();
                inner.status = SessionStatus::Complete;
                inner.full_thinking.clear();
                inner.final_result = Some(stream_result.clone());
                inner.final_title = maybe_title;
            }
            let _ = session.tx.send(SessionEvent::Complete {
                content: stream_result.content,
                usage: stream_result.usage,
                stop_reason: stream_result.stop_reason,
            });
        }
        Err(e) => {
            let msg = e.to_string();

            // The failure reason is Alloy's own message, not model or user
            // text, so it is safe to log and is the whole point of the record.
            let partial = session.inner.lock().unwrap().full_content.clone();
            let summary = turn_summary(
                "error",
                &params,
                &session,
                "error",
                &partial,
                None,
                duration_ms,
            );
            summary.record();
            summary.record_error(vault.root(), &params.conversation_id, Some(&msg));
            tracing::warn!(error = %msg, "turn failed");

            // Persist partial content, tool history, and the error on one
            // assistant record before signalling the client. The backend owns
            // this write; the frontend must not race it with a stale reload.
            let failure_kind = (e.is::<crate::providers::cli_claude::ClaudeLoginRejected>()
                || e.is::<crate::providers::cli_agy::AgyLoginRejected>())
            .then_some("provider_login_required");
            let persisted = persist_conversation_error(&session, &vault, &params, &msg, failure_kind).await;
            mark_error(&session, msg, persisted, failure_kind);
        }
    }
}

/// Whether the persisted conversation is already marked as holding private
/// material. A missing file (a brand-new conversation) is not private.
async fn conversation_is_private(vault: &Vault, conversation_id: &str) -> bool {
    match vault_writer::find_conversation_file(vault, conversation_id).await {
        Ok(path) => crate::tools::conversation_privacy::is_marked_private(&path),
        Err(_) => false,
    }
}

/// Build the metadata-only record of a finished turn. Reads counts and names
/// out of the session; deliberately never touches message text, tool arguments,
/// or tool results (see the privacy note in `crate::logging`).
fn turn_summary(
    outcome: &'static str,
    params: &StartParams,
    session: &Session,
    stop_reason: &str,
    content: &str,
    usage: Option<&Usage>,
    duration_ms: u64,
) -> crate::logging::TurnSummary {
    let (provider, model) = crate::logging::TurnSummary::split_model(&params.model);
    let (tool_calls, tool_names, failed_tools) = {
        let inner = session.inner.lock().unwrap();
        tool_call_metadata(&inner.tool_history)
    };
    crate::logging::TurnSummary {
        outcome,
        provider,
        model,
        messages: params.messages.len(),
        tool_calls,
        tool_names,
        failed_tools,
        stop_reason: stop_reason.to_string(),
        incomplete_reason: incomplete_reason(stop_reason),
        content_chars: content.chars().count(),
        content_shape: crate::logging::classify_content(content),
        input_tokens: usage.map(|u| u.input_tokens).unwrap_or(0),
        output_tokens: usage.map(|u| u.output_tokens).unwrap_or(0),
        connection_retries: usage.map(|u| u.connection_retries).unwrap_or(0),
        duration_ms,
    }
}

/// Count tool invocations and collect their unique names in call order, plus
/// the unique names of those that returned an error. Names are metadata;
/// `input` (paths, queries, URLs) and results never leave here.
fn tool_call_metadata(history: &[ToolHistoryEntry]) -> (usize, Vec<String>, Vec<String>) {
    fn push_unique(names: &mut Vec<String>, name: &str) {
        if !names.iter().any(|seen| seen == name) {
            names.push(name.to_string());
        }
    }
    let mut count = 0;
    let mut names: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    for entry in history {
        match entry {
            ToolHistoryEntry::Use { name, .. } => {
                count += 1;
                push_unique(&mut names, name);
            }
            ToolHistoryEntry::Result {
                tool_use_id,
                is_error: true,
                ..
            } => {
                let name = history.iter().find_map(|e| match e {
                    ToolHistoryEntry::Use { id, name, .. } if id == tool_use_id => Some(name),
                    _ => None,
                });
                if let Some(name) = name {
                    push_unique(&mut failed, name);
                }
            }
            ToolHistoryEntry::Result { .. } => {}
        }
    }
    (count, names, failed)
}

/// Append an explicitly-invoked (`/skill_name`) skill's instructions to a turn's
/// system prompt. A missing/blank name leaves the prompt unchanged.
fn apply_invoked_skill(
    system: Option<String>,
    invoke_skill: Option<&str>,
    skills: &crate::skill_registry::SkillRegistry,
) -> Option<String> {
    let Some(name) = invoke_skill.map(str::trim).filter(|s| !s.is_empty()) else {
        return system;
    };
    let Some(block) = crate::tools::skills::skill_block(skills, name) else {
        // The turn still runs, but without the instructions the user asked for
        // and with nothing in the reply to say so. Now that the SPA and this
        // registry load the same bundled set this should be unreachable from the
        // UI, which is precisely why it must not pass unremarked if it happens.
        tracing::warn!(
            skill = name,
            available = skills.available().len(),
            "invoked skill is unknown to the backend registry — running the turn without it"
        );
        return system;
    };
    let directive = format!(
        "{block}\n\nThe user invoked this skill via a slash command — apply it to their message."
    );
    Some(match system {
        Some(s) if !s.trim().is_empty() => format!("{s}\n\n{directive}"),
        _ => directive,
    })
}

/// Append a description of the read-only mounts this model may actually read,
/// positioning them as the user's primary knowledge base and disambiguating them
/// from the app's own `notes/`.
///
/// INVARIANT: a mount whose audience is `local` must never appear in a prompt
/// sent to a cloud provider — not its alias, not its path, not its description.
/// A cloud model is told only about `audience: all` mounts, and with none
/// configured it gets the system prompt untouched, exactly as before.
fn apply_private_dirs_hint(
    system: Option<String>,
    config: &crate::config::Config,
    model_is_local: bool,
) -> Option<String> {
    let visible = crate::tools::mounts::visible_to(config, model_is_local);
    if visible.is_empty() {
        return system;
    }
    let lines = visible
        .iter()
        .map(|d| {
            let desc = d
                .description
                .as_deref()
                .unwrap_or("the user's personal notes / knowledge base");
            format!(
                "- `{}{}/` — {}",
                crate::tools::mounts::prefix_for(d.audience),
                d.alias,
                desc
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let hint = format!(
        "The user's real notes / knowledge base live in these read-only directories:\n\
         {lines}\n\
         These are Alloy tool paths, not filesystem paths. Reach them ONLY with the \
         read_file, list_directory, and search_directory tools. Shell commands cannot \
         see them: they do not exist on disk and the shell runs outside the vault, so \
         `ls`, `rg`, or `find` will report that they are missing.\n\
         When the user asks about \"their notes\" or any personal topic, search these FIRST. \
         The vault's own `notes/` directory holds only notes created inside this app — it is NOT \
         the user's personal notes."
    );
    Some(match system {
        Some(s) if !s.trim().is_empty() => format!("{s}\n\n{hint}"),
        _ => hint,
    })
}

/// The system prompt's Tools section, for a turn whose model has `tools`.
/// Measured on Opus through Claude Code: without it, a request to build a page
/// or a game started a VM thread 2 times in 6 (it wrote the page into the
/// chat or the vault instead); with it, 6 in 6, and no tool for a question
/// that needs none.
/// How many of the GitHub App's repositories the tools section names.
const REPOS_NAMED: usize = 20;

/// The repositories a VM thread started this turn could work in, when the
/// turn can start one and a GitHub App is set up. GitHub is asked at most every
/// few minutes, and not waited on for long: a slow answer only leaves them out.
async fn vm_thread_repos(config: &crate::config::Config, tools: &[crate::types::ToolDefinition]) -> Vec<String> {
    if !tools.iter().any(|t| t.name == crate::workspace::TOOL) {
        return Vec::new();
    }
    let Some(app) = config.workspaces.as_ref().and_then(|w| w.github_app.as_ref()) else { return Vec::new() };
    match tokio::time::timeout(Duration::from_secs(5), crate::workspace::github::reachable_repos(app)).await {
        Ok(Ok(repos)) => repos,
        Ok(Err(e)) => {
            tracing::warn!("couldn't list the GitHub App's repositories: {e}");
            Vec::new()
        }
        Err(_) => Vec::new(),
    }
}

fn apply_tools_section(
    system: Option<String>,
    tools: &[crate::types::ToolDefinition],
    repos: &[String],
) -> Option<String> {
    if tools.is_empty() {
        return system;
    }
    let mut section = String::from(
        "# Tools\n\n\
         You act only through Alloy's tools. Their names may carry a prefix, such as \
         `mcp__alloy__` or `alloy.`.",
    );
    if tools.iter().any(|t| t.name == crate::workspace::TOOL) {
        section.push_str(
            "\n\nAlloy can give you a computer: `spawn_vm_thread` starts an agent in a \
             sandboxed Linux VM that writes and runs code, builds web pages and apps, works in \
             GitHub repositories and makes files. When a request needs something built, run, \
             tested or checked, start a VM thread rather than writing the whole thing into \
             the chat.",
        );
        if !repos.is_empty() {
            let named = repos.iter().take(REPOS_NAMED).map(|r| format!("`{r}`")).collect::<Vec<_>>().join(", ");
            let more = match repos.len().saturating_sub(REPOS_NAMED) {
                0 => String::new(),
                n => format!(", and {n} more"),
            };
            section.push_str(&format!(
                " GitHub repositories it can work in, for its `repo`, most recently pushed first: {named}{more}."
            ));
        }
    }
    Some(match system {
        Some(s) if !s.trim().is_empty() => format!("{s}\n\n{section}"),
        _ => section,
    })
}

/// Remove the leading `/skill_name` token from the most recent user message so
/// providers (notably the Claude Code CLI) don't treat it as a slash command.
/// Only strips when the prefix is followed by whitespace or end-of-string.
fn strip_invocation_prefix(
    mut messages: Vec<WireMessage>,
    invoke_skill: Option<&str>,
) -> Vec<WireMessage> {
    let Some(name) = invoke_skill.map(str::trim).filter(|s| !s.is_empty()) else {
        return messages;
    };
    if let Some(m) = messages.iter_mut().rev().find(|m| m.role == "user") {
        let prefix = format!("/{name}");
        if let Some(rest) = m.content.strip_prefix(&prefix) {
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                m.content = rest.trim_start().to_string();
            }
        }
    }
    messages
}

async fn persist_conversation_error(
    session: &Session,
    vault: &Vault,
    params: &StartParams,
    message: &str,
    failure_kind: Option<&'static str>,
) -> bool {
    if params.skip_persist {
        return false;
    }

    let (content, partial_reasoning, assistant_message_id, tool_use, contains_private) = {
        let inner = session.inner.lock().unwrap();
        let content = if inner.full_content.trim().is_empty() {
            String::new()
        } else {
            inner.full_content.clone()
        };
        // Read before `mark_error` clears the buffer. Already bounded, with
        // its truncation marker, by `append_bounded_thinking`.
        let partial_reasoning = Some(inner.full_thinking.clone()).filter(|t| !t.trim().is_empty());
        (
            content,
            partial_reasoning,
            inner.assistant_message_id.clone(),
            collect_tool_uses(&inner.tool_history),
            inner.private_read.load(std::sync::atomic::Ordering::Relaxed),
        )
    };
    let write = AssistantWrite {
        conversation_id: params.conversation_id.clone(),
        assistant_message_id,
        content,
        error: Some(message.to_string()),
        failure_kind,
        partial_reasoning,
        // A failed turn is already labelled by its error; the two markers are
        // mutually exclusive by construction.
        incomplete_reason: None,
        usage: None,
        compacted: None,
        tool_use,
        contains_private,
    };
    match vault_writer::append_assistant_message(vault, write).await {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!("failed to persist conversation error: {}", error);
            false
        }
    }
}

/// Map a terminal stop reason onto the marker persisted with the message. Only
/// outcomes that shipped a real answer built on incomplete work qualify — an
/// ordinary completion, a cancellation, and a failure are all left unmarked.
///
/// `max_tokens` is included because it is the same silent truncation seen from
/// the user's side: a real 621s research turn ended mid-word at 27k characters
/// and read as a finished answer. Codes are product-facing, not provider-facing.
fn incomplete_reason(stop_reason: &str) -> Option<String> {
    match stop_reason {
        crate::tool_loop::STOP_REASON_CONTEXT_BUDGET => Some("context_budget".to_string()),
        crate::tool_loop::STOP_REASON_ITERATION_LIMIT => Some("iteration_limit".to_string()),
        "max_tokens" => Some("output_limit".to_string()),
        _ => None,
    }
}

fn mark_error(session: &Session, msg: String, persisted: bool, failure_kind: Option<&'static str>) {
    tracing::error!("session error: {}", msg);
    {
        let mut inner = session.inner.lock().unwrap();
        inner.status = SessionStatus::Error;
        let thinking = std::mem::take(&mut inner.full_thinking);
        inner.failed_reasoning = Some(thinking).filter(|t| !t.trim().is_empty());
        inner.error_message = Some(msg.clone());
        inner.error_persisted = persisted;
        inner.failure_kind = failure_kind;
    }
    let _ = session.tx.send(SessionEvent::Error {
        message: msg,
        persisted,
    });
}

/// Fold a session's `tool_history` (interleaved Use/Result entries) into the
/// flat `PersistedToolUse` shape the conversation YAML stores. Each `Use` is
/// paired with its `Result` by id; the result string is truncated to 500 chars
/// to match the live-display truncation in
/// [src/services/server-streaming.ts](src/services/server-streaming.ts).
fn collect_tool_uses(history: &[ToolHistoryEntry]) -> Vec<PersistedToolUse> {
    let mut results: HashMap<&str, (&str, bool)> = HashMap::new();
    for entry in history {
        if let ToolHistoryEntry::Result {
            tool_use_id,
            content,
            is_error,
        } = entry
        {
            results.insert(tool_use_id.as_str(), (content.as_str(), *is_error));
        }
    }
    history
        .iter()
        .filter_map(|entry| match entry {
            ToolHistoryEntry::Use { id, name, input } => {
                let (result, is_error) = match results.get(id.as_str()) {
                    Some((content, err)) => (
                        Some(content.chars().take(500).collect::<String>()),
                        err.then_some(true),
                    ),
                    None => (None, None),
                };
                Some(PersistedToolUse {
                    tool_type: name.clone(),
                    input: Some(input.clone()),
                    result,
                    is_error,
                })
            }
            ToolHistoryEntry::Result { .. } => None,
        })
        .collect()
}

struct SessionToolSink {
    session: Arc<Session>,
    activity: Activity,
}

impl ToolEventSink for SessionToolSink {
    fn on_tool_use(&self, call: &ToolCall) {
        self.activity.touch();
        {
            let mut inner = self.session.inner.lock().unwrap();
            if let Some(ToolHistoryEntry::Use { name, input, .. }) = inner
                .tool_history
                .iter_mut()
                .find(|entry| matches!(entry, ToolHistoryEntry::Use { id, .. } if id == &call.id))
            {
                // Providers may learn richer metadata after a tool starts
                // (Codex web search supplies its query only on completion).
                // Replace by call id so persistence and replay contain one pill.
                *name = call.name.clone();
                *input = call.input.clone();
            } else {
                inner.tool_history.push(ToolHistoryEntry::Use {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    input: call.input.clone(),
                });
            }
        }
        // Live subscribers also receive the update; the client upserts by id.
        let _ = self.session.tx.send(SessionEvent::ToolUse(call.clone()));
    }

    fn on_tool_result(&self, result: &ToolResult) {
        self.activity.touch();
        {
            let mut inner = self.session.inner.lock().unwrap();
            inner.tool_history.push(ToolHistoryEntry::Result {
                tool_use_id: result.tool_use_id.clone(),
                content: result.content.clone(),
                is_error: result.is_error.unwrap_or(false),
            });
        }
        let _ = self
            .session
            .tx
            .send(SessionEvent::ToolResult(result.clone()));
    }
}

/// Final outcome of a streaming session — used by callers (like the
/// scheduled-task executor) that need to await completion synchronously rather
/// than fan events out over SSE.
#[derive(Debug, Clone)]
pub struct SessionOutcome {
    pub content: String,
    pub usage: Option<Usage>,
    pub stop_reason: String,
}

/// A failed `run_to_completion` turn. Displays as the familiar
/// `session error: …` text; callers that want the salvage downcast to it.
#[derive(Debug)]
pub struct TurnFailed {
    pub failure_kind: Option<&'static str>,
    pub message: String,
    /// Bounded tail of the thinking streamed before the failure, if any.
    pub partial_reasoning: Option<String>,
}

impl std::fmt::Display for TurnFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "session error: {}", self.message)
    }
}

impl std::error::Error for TurnFailed {}

fn turn_failed(session: &Session, message: String) -> anyhow::Error {
    let inner = session.inner.lock().unwrap();
    TurnFailed {
        message,
        partial_reasoning: inner.failed_reasoning.clone(),
        failure_kind: inner.failure_kind,
    }
    .into()
}

/// Run a streaming session and await its terminal event. Used by
/// programmatic callers (scheduled tasks, internal jobs) that want the final
/// result rather than an SSE stream.
#[allow(clippy::too_many_arguments)]
pub async fn run_to_completion(
    registry: &SessionRegistry,
    providers: ProviderRegistry,
    vault: Arc<Vault>,
    tools: Arc<ToolRegistry>,
    model_cache: Arc<ModelCache>,
    compaction: CompactionSettings,
    self_base_url: Option<String>,
    params: StartParams,
) -> anyhow::Result<SessionOutcome> {
    let session = start_session(
        registry,
        providers,
        vault,
        tools,
        model_cache,
        compaction,
        self_base_url,
        params,
    )?;
    let mut rx = session.subscribe();

    // Cover the race where the background task already finished between
    // `start_session` returning and us subscribing.
    {
        let inner = session.inner.lock().unwrap();
        match inner.status {
            SessionStatus::Complete => {
                if let Some(r) = inner.final_result.clone() {
                    return Ok(SessionOutcome {
                        content: r.content,
                        usage: r.usage,
                        stop_reason: r.stop_reason,
                    });
                }
            }
            SessionStatus::Error => {
                let message = inner.error_message.clone().unwrap_or_default();
                drop(inner);
                return Err(turn_failed(&session, message));
            }
            SessionStatus::Streaming => {}
        }
    }

    loop {
        match rx.recv().await {
            Ok(SessionEvent::Complete {
                content,
                usage,
                stop_reason,
            }) => {
                return Ok(SessionOutcome {
                    content,
                    usage,
                    stop_reason,
                });
            }
            Ok(SessionEvent::Error { message, .. }) => {
                return Err(turn_failed(&session, message));
            }
            // Ignore chunks, tool events, title.
            Ok(_) => continue,
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => {
                // No more events incoming — fall back to whatever the
                // session state holds.
                let inner = session.inner.lock().unwrap();
                if let Some(r) = inner.final_result.clone() {
                    return Ok(SessionOutcome {
                        content: r.content,
                        usage: r.usage,
                        stop_reason: r.stop_reason,
                    });
                }
                if let Some(err) = inner.error_message.clone() {
                    drop(inner);
                    return Err(turn_failed(&session, err));
                }
                anyhow::bail!("session channel closed without a final event");
            }
        }
    }
}

/// Stop a session. Returns the session if it existed so the caller can
/// report partial content.
pub fn stop_session(registry: &SessionRegistry, id: &str) -> Option<Arc<Session>> {
    let session = registry.get(id)?;
    let was_streaming = session.inner.lock().unwrap().status == SessionStatus::Streaming;
    if was_streaming {
        let _ = session.cancel.send(true);
    }
    Some(session)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use serde_json::json;

    use crate::config::Config;
    use crate::providers::{Provider, StreamRequest};
    use crate::skill_registry::SkillRegistry;

    fn skills_with(name: &str, body: &str) -> SkillRegistry {
        let dir = tempfile::tempdir().unwrap();
        let sd = dir.path().join("skills").join(name);
        std::fs::create_dir_all(&sd).unwrap();
        std::fs::write(
            sd.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: d\n---\n\n{body}\n"),
        )
        .unwrap();
        let reg = SkillRegistry::new();
        reg.load(dir.path());
        reg
    }

    #[tokio::test]
    async fn a_marked_conversation_taints_every_later_turn() {
        let dir = tempfile::tempdir().unwrap();
        let conversations = dir.path().join("conversations");
        std::fs::create_dir_all(&conversations).unwrap();
        std::fs::write(
            conversations.join("c-private-movie.yaml"),
            "id: c-private\nmodel: mlx/q\ncreated: x\nupdated: x\nprivate: true\nmessages: []\n",
        )
        .unwrap();
        std::fs::write(
            conversations.join("c-plain-chat.yaml"),
            "id: c-plain\nmodel: mlx/q\ncreated: x\nupdated: x\nmessages: []\n",
        )
        .unwrap();
        let vault = Vault::new(dir.path().to_path_buf()).unwrap();
        assert!(conversation_is_private(&vault, "c-private").await);
        assert!(!conversation_is_private(&vault, "c-plain").await);
        assert!(!conversation_is_private(&vault, "brand-new").await);
    }

    #[test]
    fn interactive_clients_cannot_enable_internal_task_policy() {
        let params: StartParams = serde_json::from_value(json!({
            "sessionId": "s",
            "conversationId": "c",
            "model": "mlx/test",
            "messages": [],
            "retryConnect": true,
            "executionPolicy": {
                "maxIterations": 100,
                "maxWebSearches": 50,
                "maxOutputTokens": 32768
            }
        }))
        .unwrap();
        assert!(!params.retry_connect);
        assert_eq!(params.execution_policy, ExecutionPolicy::interactive());
    }

    /// Only an answer whose work was cut short gets a marker. A normal
    /// completion and a cancellation stay unlabelled so the notice keeps meaning
    /// something when it does appear.
    #[test]
    fn truncated_turns_are_labelled_and_ordinary_ones_are_not() {
        assert_eq!(
            incomplete_reason(crate::tool_loop::STOP_REASON_CONTEXT_BUDGET),
            Some("context_budget".to_string())
        );
        assert_eq!(
            incomplete_reason(crate::tool_loop::STOP_REASON_ITERATION_LIMIT),
            Some("iteration_limit".to_string())
        );
        // Observed in a real 621s research turn: the answer ended mid-word and
        // looked complete.
        assert_eq!(
            incomplete_reason("max_tokens"),
            Some("output_limit".to_string())
        );
        for ordinary in ["end_turn", "tool_use", "cancelled"] {
            assert_eq!(incomplete_reason(ordinary), None, "{ordinary}");
        }
    }

    #[tokio::test]
    async fn turns_that_may_not_start_threads_get_every_other_tool() {
        let dir = tempfile::tempdir().unwrap();
        let registry = ToolRegistry::new(
            Arc::new(Config::default()),
            Arc::new(Vault::new(dir.path().to_path_buf()).unwrap()),
            ProviderRegistry::from_configs(&[]),
            Arc::new(SkillRegistry::new()),
        );
        let thread = tools_for_stream(true, &registry, None).await;
        assert!(!thread.iter().any(|tool| tool.name == "spawn_thread"));
        assert!(thread.iter().any(|tool| tool.name == "read_file"));
        assert!(!crate::types::builtin_tools().iter().any(|tool| tool.name == "spawn_subagent"));
        assert!(tools_for_stream(false, &registry, None).await.is_empty());
    }

    #[test]
    fn interactive_clients_cannot_grant_threads_or_lower_trust() {
        let params: StartParams = serde_json::from_value(json!({
            "sessionId": "s",
            "conversationId": "c",
            "model": "mlx/test",
            "messages": [],
            "threads": true,
            "cloudTrustOnly": true,
        }))
        .unwrap();
        assert!(params.threads.is_none());
        assert!(!params.cloud_trust_only);
    }

    #[test]
    fn thinking_buffer_is_bounded_at_a_utf8_boundary() {
        let mut value = "é".repeat(MAX_THINKING_BYTES);
        append_bounded_thinking(&mut value, "tail");
        assert!(value.len() <= MAX_THINKING_BYTES);
        assert!(value.starts_with(THINKING_TRUNCATED_MARKER));
        assert!(value.ends_with("tail"));
    }

    struct ThinkingProvider;

    #[async_trait]
    impl Provider for ThinkingProvider {
        async fn stream(&self, req: StreamRequest) -> anyhow::Result<StreamResult> {
            let _ = req
                .delta_tx
                .send(ProviderStreamEvent::Thinking("secret scratch work".into()));
            let _ = req
                .delta_tx
                .send(ProviderStreamEvent::Content("visible answer".into()));
            Ok(StreamResult {
                content: "visible answer".into(),
                usage: None,
                stop_reason: "end_turn".into(),
                tool_calls: vec![],
            })
        }

        async fn generate_title(&self, _user: &str, _assistant: &str, _model: &str) -> String {
            String::new()
        }

        fn supports_tools(&self, _model: &str) -> bool {
            false
        }
    }

    /// Streams reasoning and part of an answer, then fails — or, with
    /// `until_stopped`, waits for Stop and ends the way most providers end a
    /// stopped turn: successfully, with what it had.
    struct FailingThinkingProvider {
        thinking: &'static str,
        until_stopped: bool,
    }

    #[async_trait]
    impl Provider for FailingThinkingProvider {
        async fn stream(&self, mut req: StreamRequest) -> anyhow::Result<StreamResult> {
            if !self.thinking.is_empty() {
                let _ = req
                    .delta_tx
                    .send(ProviderStreamEvent::Thinking(self.thinking.into()));
            }
            let _ = req
                .delta_tx
                .send(ProviderStreamEvent::Content("partial answer".into()));
            if !self.until_stopped {
                anyhow::bail!("upstream connection reset")
            }
            while !*req.cancel.borrow() {
                req.cancel.changed().await?;
            }
            Ok(StreamResult {
                content: "partial answer".into(),
                usage: None,
                stop_reason: "end_turn".into(),
                tool_calls: vec![],
            })
        }

        async fn generate_title(&self, _user: &str, _assistant: &str, _model: &str) -> String {
            String::new()
        }

        fn supports_tools(&self, _model: &str) -> bool {
            false
        }
    }

    struct TitleProvider {
        received_model: Arc<Mutex<Option<String>>>,
    }

    #[async_trait]
    impl Provider for TitleProvider {
        async fn stream(&self, req: StreamRequest) -> anyhow::Result<StreamResult> {
            let content = "The title path is fixed.".to_string();
            let _ = req
                .delta_tx
                .send(ProviderStreamEvent::Content(content.clone()));
            Ok(StreamResult {
                content,
                usage: None,
                stop_reason: "end_turn".into(),
                tool_calls: vec![],
            })
        }

        fn title_model(&self, _conversation_model: &str) -> String {
            "default".into()
        }

        async fn generate_title(&self, _user: &str, _assistant: &str, model: &str) -> String {
            *self.received_model.lock().unwrap() = Some(model.to_string());
            "Codex Conversation Naming".into()
        }

        fn supports_tools(&self, _model: &str) -> bool {
            false
        }
    }

    #[tokio::test]
    async fn first_turn_title_reaches_persistence_and_replay_state() {
        let dir = tempfile::tempdir().unwrap();
        let conversations = dir.path().join("conversations");
        std::fs::create_dir(&conversations).unwrap();
        let original_path = conversations.join("conv.yaml");
        std::fs::write(
            &original_path,
            "id: conv\ntitle: Initial fallback\nmodel: work-codex/gpt-account-model\ncreated: now\nupdated: now\nmessages: []\n",
        )
        .unwrap();

        let received_model = Arc::new(Mutex::new(None));
        let provider = Arc::new(TitleProvider {
            received_model: received_model.clone(),
        });
        let vault = Arc::new(Vault::new(dir.path().to_path_buf()).unwrap());
        let providers = ProviderRegistry::from_test_provider("work-codex", provider);
        let config = Arc::new(Config::default());
        let tools = Arc::new(ToolRegistry::new(
            config,
            vault.clone(),
            providers.clone(),
            Arc::new(SkillRegistry::new()),
        ));
        let sessions = SessionRegistry::new();

        run_to_completion(
            &sessions,
            providers,
            vault,
            tools,
            Arc::new(ModelCache::new()),
            CompactionSettings::default(),
            None,
            StartParams {
                session_id: "title-session".into(),
                conversation_id: "conv".into(),
                assistant_message_id: Some("assistant".into()),
                model: "work-codex/gpt-account-model".into(),
                effort: None,
                messages: vec![user_msg("why is naming broken?")],
                system_prompt: None,
                is_first_message: true,
                user_message_content: "why is naming broken?".into(),
                invoke_skill: None,
                skip_persist: false,
                retry_connect: false,
                execution_policy: ExecutionPolicy::interactive(),
                threads: None,
                cloud_trust_only: false,
            },
        )
        .await
        .unwrap();

        assert_eq!(received_model.lock().unwrap().as_deref(), Some("default"));
        let renamed_path = conversations.join("conv-codex-conversation-naming.yaml");
        assert!(renamed_path.exists());
        assert!(!original_path.exists());
        let yaml = std::fs::read_to_string(renamed_path).unwrap();
        assert!(yaml.contains("title: Codex Conversation Naming"), "{yaml}");

        // The SSE route reads this field for both live completion and replay,
        // so a reconnect receives the same title persisted above.
        let session = sessions.get("title-session").unwrap();
        assert_eq!(
            session.inner.lock().unwrap().final_title.as_deref(),
            Some("Codex Conversation Naming")
        );
    }

    struct OutputCapProvider {
        received: Arc<Mutex<Vec<u32>>>,
    }

    #[async_trait]
    impl Provider for OutputCapProvider {
        async fn stream(&self, req: StreamRequest) -> anyhow::Result<StreamResult> {
            self.received
                .lock()
                .unwrap()
                .push(req.execution_policy.max_output_tokens);
            Ok(StreamResult {
                content: "ok".into(),
                usage: None,
                stop_reason: "end_turn".into(),
                tool_calls: vec![],
            })
        }

        async fn generate_title(&self, _user: &str, _assistant: &str, _model: &str) -> String {
            String::new()
        }

        fn supports_tools(&self, _model: &str) -> bool {
            false
        }
    }

    /// A reasoning model's hidden thinking counts against the reply cap, so a
    /// local model's chat turn gets the largest budget; cloud chat keeps 8,192.
    #[tokio::test]
    async fn local_chat_turns_get_the_largest_reply_budget() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("conversations")).unwrap();
        let config_path = dir.path().join("config.yaml");
        std::fs::write(
            &config_path,
            "version: 2\nproviders:\n\
             - id: mlx\n  kind: openai_compatible\n  baseUrl: http://127.0.0.1:1/v1\n  local: true\n\
             - id: cloud\n  kind: openai_compatible\n  baseUrl: https://example.com/v1\n  apiKey: x\n",
        )
        .unwrap();
        let config = Arc::new(Config::load(&config_path).unwrap());

        for (provider_id, expected) in [
            ("mlx", crate::execution_policy::LOCAL_MAX_OUTPUT_TOKENS),
            ("cloud", crate::execution_policy::INTERACTIVE_MAX_OUTPUT_TOKENS),
        ] {
            let received = Arc::new(Mutex::new(Vec::new()));
            let provider = Arc::new(OutputCapProvider { received: received.clone() });
            let vault = Arc::new(Vault::new(dir.path().to_path_buf()).unwrap());
            let providers = ProviderRegistry::from_test_provider(provider_id, provider);
            let tools = Arc::new(ToolRegistry::new(
                config.clone(),
                vault.clone(),
                providers.clone(),
                Arc::new(SkillRegistry::new()),
            ));
            run_to_completion(
                &SessionRegistry::new(),
                providers,
                vault,
                tools,
                Arc::new(ModelCache::new()),
                CompactionSettings::default(),
                None,
                StartParams {
                    session_id: format!("{provider_id}-session"),
                    conversation_id: format!("{provider_id}-conv"),
                    assistant_message_id: Some("assistant".into()),
                    model: format!("{provider_id}/model"),
                    effort: None,
                    messages: vec![user_msg("synthesize my notes")],
                    system_prompt: None,
                    is_first_message: false,
                    user_message_content: "synthesize my notes".into(),
                    invoke_skill: None,
                    skip_persist: true,
                    retry_connect: false,
                    execution_policy: ExecutionPolicy::interactive(),
                    threads: None,
                    cloud_trust_only: false,
                },
            )
            .await
            .unwrap();
            assert_eq!(*received.lock().unwrap(), vec![expected], "{provider_id}");
        }
    }

    #[tokio::test]
    async fn provider_thinking_never_enters_persisted_messages() {
        let dir = tempfile::tempdir().unwrap();
        let conversations = dir.path().join("conversations");
        std::fs::create_dir(&conversations).unwrap();
        let conversation_path = conversations.join("conv.yaml");
        std::fs::write(
            &conversation_path,
            "id: conv\nmodel: test/model\ncreated: now\nupdated: now\nmessages: []\n",
        )
        .unwrap();

        let vault = Arc::new(Vault::new(dir.path().to_path_buf()).unwrap());
        let providers = ProviderRegistry::from_test_provider("test", Arc::new(ThinkingProvider));
        let config = Arc::new(Config::default());
        let tools = Arc::new(ToolRegistry::new(
            config,
            vault.clone(),
            providers.clone(),
            Arc::new(SkillRegistry::new()),
        ));
        let sessions = SessionRegistry::new();
        let outcome = run_to_completion(
            &sessions,
            providers,
            vault,
            tools,
            Arc::new(ModelCache::new()),
            CompactionSettings::default(),
            None,
            StartParams {
                session_id: "session".into(),
                conversation_id: "conv".into(),
                assistant_message_id: Some("assistant".into()),
                model: "test/model".into(),
                effort: None,
                messages: vec![user_msg("hello")],
                system_prompt: None,
                is_first_message: false,
                user_message_content: "hello".into(),
                invoke_skill: None,
                skip_persist: false,
                retry_connect: false,
                execution_policy: ExecutionPolicy::interactive(),
                threads: None,
                cloud_trust_only: false,
            },
        )
        .await
        .unwrap();

        assert_eq!(outcome.content, "visible answer");
        let yaml = std::fs::read_to_string(conversation_path).unwrap();
        assert!(yaml.contains("visible answer"));
        assert!(!yaml.contains("secret scratch work"), "got:\n{yaml}");
        assert!(!yaml.contains("thinking:"), "got:\n{yaml}");
        let session = sessions.get("session").unwrap();
        assert!(session.inner.lock().unwrap().full_thinking.is_empty());
    }

    /// Run one turn against `provider` in a fresh vault, pressing Stop once
    /// its reasoning has arrived if it waits for that. Returns whether the turn
    /// failed, and the conversation's YAML afterwards.
    async fn run_failing_turn(provider: Arc<dyn Provider>, press_stop: bool) -> (bool, String) {
        let dir = tempfile::tempdir().unwrap();
        let conversations = dir.path().join("conversations");
        std::fs::create_dir(&conversations).unwrap();
        let conversation_path = conversations.join("conv.yaml");
        std::fs::write(
            &conversation_path,
            "id: conv\nmodel: test/model\ncreated: now\nupdated: now\nmessages: []\n",
        )
        .unwrap();

        let vault = Arc::new(Vault::new(dir.path().to_path_buf()).unwrap());
        let providers = ProviderRegistry::from_test_provider("test", provider);
        let tools = Arc::new(ToolRegistry::new(
            Arc::new(Config::default()),
            vault.clone(),
            providers.clone(),
            Arc::new(SkillRegistry::new()),
        ));
        let sessions = SessionRegistry::new();
        let session = start_session(
            &sessions,
            providers,
            vault,
            tools,
            Arc::new(ModelCache::new()),
            CompactionSettings::default(),
            None,
            StartParams {
                session_id: "session".into(),
                conversation_id: "conv".into(),
                assistant_message_id: Some("assistant".into()),
                model: "test/model".into(),
                effort: None,
                messages: vec![user_msg("hello")],
                system_prompt: None,
                is_first_message: false,
                user_message_content: "hello".into(),
                invoke_skill: None,
                skip_persist: false,
                retry_connect: false,
                execution_policy: ExecutionPolicy::interactive(),
                threads: None,
                cloud_trust_only: false,
            },
        )
        .unwrap();
        let status = || session.inner.lock().unwrap().status.clone();
        // Content follows the reasoning, so once it lands both have arrived.
        let streamed = || !session.inner.lock().unwrap().full_content.is_empty();
        for _ in 0..400 {
            if status() != SessionStatus::Streaming || (press_stop && streamed()) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        if press_stop {
            stop_session(&sessions, "session");
        }
        for _ in 0..400 {
            if status() != SessionStatus::Streaming {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let failed = status() == SessionStatus::Error;
        let yaml = std::fs::read_to_string(&conversation_path).unwrap();
        // Only the YAML is written: no Markdown preview beside it.
        assert!(!conversation_path.with_extension("md").exists());
        (failed, yaml)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejected_claude_login_is_classified_without_persisting_the_raw_cli_result() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("claude");
        std::fs::write(&cli, r#"#!/bin/sh
read input
echo '{"type":"result","is_error":true,"api_error_status":401,"result":"Failed to authenticate: TEST_SECRET_CANARY"}'
"#).unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let cfg = serde_json::from_value(serde_json::json!({
            "id": "test", "kind": "cli", "adapter": "claude", "command": cli
        })).unwrap();
        let provider = Arc::new(crate::providers::cli_claude::CliClaudeProvider::new(&cfg));
        let (failed, yaml) = run_failing_turn(provider.clone(), false).await;
        assert!(provider.needs_login());
        let doc: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        let message = &doc["messages"][0];
        assert!(failed);
        assert_eq!(message["failureKind"], "provider_login_required");
        assert_eq!(message["content"], "");
        assert!(message["error"].as_str().unwrap().contains("claude setup-token"));
        assert!(!yaml.contains("TEST_SECRET_CANARY"));
        std::fs::write(&cli, r#"#!/bin/sh
read input
echo '{"type":"result","is_error":false,"result":"Logged back in"}'
"#).unwrap();
        let (failed, _) = run_failing_turn(provider.clone(), false).await;
        assert!(!failed && !provider.needs_login());
    }

    #[tokio::test]
    async fn a_failed_turn_keeps_the_reasoning_it_streamed() {
        let (failed, yaml) = run_failing_turn(Arc::new(FailingThinkingProvider {
            thinking: "checking the schedule\nthen the budget",
            until_stopped: false,
        }), false)
        .await;

        assert!(failed);
        // Saved on the one failed assistant record, beside the partial answer
        // and the error.
        let doc: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        let message = &doc["messages"][0];
        assert_eq!(message["content"], "partial answer");
        assert!(message["error"]
            .as_str()
            .unwrap()
            .contains("connection reset"));
        assert_eq!(
            message["partialReasoning"],
            "checking the schedule\nthen the budget"
        );
    }

    /// Scheduled tasks persist nothing themselves (`skip_persist`), so the
    /// reasoning has to reach them through `run_to_completion`'s error.
    #[tokio::test]
    async fn run_to_completion_failure_carries_the_reasoning() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Arc::new(Vault::new(dir.path().to_path_buf()).unwrap());
        let providers = ProviderRegistry::from_test_provider(
            "test",
            Arc::new(FailingThinkingProvider {
                thinking: "summing the week's rows",
                until_stopped: false,
            }),
        );
        let tools = Arc::new(ToolRegistry::new(
            Arc::new(Config::default()),
            vault.clone(),
            providers.clone(),
            Arc::new(SkillRegistry::new()),
        ));
        let error = run_to_completion(
            &SessionRegistry::new(),
            providers,
            vault,
            tools,
            Arc::new(ModelCache::new()),
            CompactionSettings::default(),
            None,
            StartParams {
                session_id: "task-session".into(),
                conversation_id: "task".into(),
                assistant_message_id: None,
                model: "test/model".into(),
                effort: None,
                messages: vec![user_msg("weekly review")],
                system_prompt: None,
                is_first_message: false,
                user_message_content: "weekly review".into(),
                invoke_skill: None,
                skip_persist: true,
                retry_connect: false,
                execution_policy: ExecutionPolicy::interactive(),
                threads: None,
                cloud_trust_only: false,
            },
        )
        .await
        .unwrap_err();

        assert!(error.to_string().starts_with("session error: "), "{error}");
        assert!(error.to_string().contains("connection reset"), "{error}");
        let failed = error.downcast_ref::<TurnFailed>().expect("typed failure");
        assert_eq!(
            failed.partial_reasoning.as_deref(),
            Some("summing the week's rows")
        );
    }

    /// Streams a little, then never again: a CLI that stopped answering.
    struct GoesSilentProvider;

    #[async_trait]
    impl Provider for GoesSilentProvider {
        async fn stream(&self, req: StreamRequest) -> anyhow::Result<StreamResult> {
            let _ = req
                .delta_tx
                .send(ProviderStreamEvent::Content("partial answer".into()));
            std::future::pending::<()>().await;
            unreachable!()
        }

        async fn generate_title(&self, _user: &str, _assistant: &str, _model: &str) -> String {
            String::new()
        }

        fn supports_tools(&self, _model: &str) -> bool {
            false
        }
    }

    /// Slow but steady: some sign of progress every nine minutes, for over
    /// half an hour.
    struct SlowProvider;

    #[async_trait]
    impl Provider for SlowProvider {
        async fn stream(&self, req: StreamRequest) -> anyhow::Result<StreamResult> {
            let nine_minutes = Duration::from_secs(9 * 60);
            tokio::time::sleep(nine_minutes).await;
            let _ = req
                .delta_tx
                .send(ProviderStreamEvent::Thinking("weighing it".into()));
            tokio::time::sleep(nine_minutes).await;
            req.tool_sink.on_tool_use(&ToolCall {
                id: "search-1".into(),
                name: "web_search".into(),
                input: json!({}),
            });
            tokio::time::sleep(nine_minutes).await;
            req.tool_sink.on_tool_result(&ToolResult {
                tool_use_id: "search-1".into(),
                content: "results".into(),
                is_error: None,
            });
            tokio::time::sleep(nine_minutes).await;
            let _ = req
                .delta_tx
                .send(ProviderStreamEvent::Content("done".into()));
            Ok(StreamResult {
                content: "done".into(),
                usage: None,
                stop_reason: "end_turn".into(),
                tool_calls: vec![],
            })
        }

        async fn generate_title(&self, _user: &str, _assistant: &str, _model: &str) -> String {
            String::new()
        }

        fn supports_tools(&self, _model: &str) -> bool {
            false
        }
    }

    /// A scheduled task's turn, which runs with nobody watching.
    async fn run_task_turn(provider: Arc<dyn Provider>) -> anyhow::Result<SessionOutcome> {
        let dir = tempfile::tempdir().unwrap();
        let vault = Arc::new(Vault::new(dir.path().to_path_buf()).unwrap());
        let providers = ProviderRegistry::from_test_provider("test", provider);
        let tools = Arc::new(ToolRegistry::new(
            Arc::new(Config::default()),
            vault.clone(),
            providers.clone(),
            Arc::new(SkillRegistry::new()),
        ));
        run_to_completion(
            &SessionRegistry::new(),
            providers,
            vault,
            tools,
            Arc::new(ModelCache::new()),
            CompactionSettings::default(),
            None,
            StartParams {
                session_id: "task-session".into(),
                conversation_id: "task".into(),
                assistant_message_id: None,
                model: "test/model".into(),
                effort: None,
                messages: vec![user_msg("check the price")],
                system_prompt: None,
                is_first_message: false,
                user_message_content: "check the price".into(),
                invoke_skill: None,
                skip_persist: true,
                retry_connect: false,
                execution_policy: ExecutionPolicy::interactive(),
                threads: None,
                cloud_trust_only: false,
            },
        )
        .await
    }

    #[tokio::test(start_paused = true)]
    async fn a_turn_that_goes_silent_fails_after_ten_minutes() {
        let started = tokio::time::Instant::now();
        let error = run_task_turn(Arc::new(GoesSilentProvider))
            .await
            .expect_err("a silent turn must fail, not wait forever");

        assert!(
            error
                .to_string()
                .contains("test/model sent nothing for 10 minutes, so Alloy stopped this turn."),
            "{error}"
        );
        let waited = started.elapsed();
        assert!(waited >= SILENCE_LIMIT && waited < SILENCE_LIMIT + Duration::from_secs(5), "{waited:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_turn_that_keeps_making_progress_is_not_cut_off() {
        let outcome = run_task_turn(Arc::new(SlowProvider)).await.unwrap();
        assert_eq!(outcome.content, "done");
    }

    #[test]
    fn a_vm_turn_is_left_to_its_own_limit() {
        assert_eq!(silence_limit(false), Some(Duration::from_secs(10 * 60)));
        assert_eq!(silence_limit(true), None);
    }

    #[tokio::test]
    async fn a_failed_turn_without_reasoning_records_none() {
        let (failed, yaml) = run_failing_turn(Arc::new(FailingThinkingProvider {
            thinking: "",
            until_stopped: false,
        }), false)
        .await;

        assert!(failed);
        assert!(yaml.contains("partial answer"));
        assert!(!yaml.contains("partialReasoning"), "got:\n{yaml}");
    }

    #[tokio::test]
    async fn a_stopped_turn_keeps_the_reasoning_it_streamed() {
        // A long local-model run stopped early: what it had worked out so far
        // is the point of keeping it.
        let (failed, yaml) = run_failing_turn(Arc::new(FailingThinkingProvider {
            thinking: "weighing the three options",
            until_stopped: true,
        }), true)
        .await;

        assert!(!failed);
        let doc: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        let message = &doc["messages"][0];
        assert_eq!(message["content"], "partial answer");
        assert!(message.get("error").is_none(), "got:\n{yaml}");
        assert_eq!(message["partialReasoning"], "weighing the three options");
    }

    #[test]
    fn invoked_skill_appends_block_to_system_prompt() {
        let reg = skills_with("research", "Do deep research.");
        let out = apply_invoked_skill(Some("BASE".into()), Some("research"), &reg).unwrap();
        assert!(out.starts_with("BASE\n\n"));
        assert!(out.contains("# Skill: research"));
        assert!(out.contains("Do deep research."));
        assert!(out.contains("invoked this skill via a slash command"));
    }

    fn cfg_with_mount(desc: Option<&str>) -> crate::config::Config {
        crate::config::Config {
            private_read_only_dirs: vec![crate::config::PrivateDir {
                alias: "obsidian_vault".into(),
                path: "/Users/x/Notes".into(),
                exclude_dirs: vec![],
                description: desc.map(str::to_string),
                audience: crate::config::Audience::Local,
            }],
            ..crate::config::Config::default()
        }
    }

    #[test]
    fn private_hint_local_uses_description_and_positions_as_primary() {
        let cfg = cfg_with_mount(Some("The user's Obsidian knowledge base."));
        let out = apply_private_dirs_hint(Some("BASE".into()), &cfg, true).unwrap();
        assert!(out.starts_with("BASE\n\n"));
        assert!(out.contains("private/obsidian_vault/"));
        assert!(out.contains("The user's Obsidian knowledge base."));
        assert!(out.contains("search these FIRST"));
        assert!(out.contains("NOT")); // disambiguates the app's notes/
    }

    #[test]
    fn private_hint_falls_back_without_description() {
        let cfg = cfg_with_mount(None);
        let out = apply_private_dirs_hint(Some("BASE".into()), &cfg, true).unwrap();
        assert!(out.contains("personal notes / knowledge base"));
    }

    // INVARIANT: cloud models must never see the private mounts.
    #[test]
    fn private_hint_never_shown_to_cloud_models() {
        let cfg = cfg_with_mount(Some("secret notes"));
        let out = apply_private_dirs_hint(Some("BASE".into()), &cfg, false);
        assert_eq!(out, Some("BASE".into())); // untouched
        assert!(!out.unwrap().contains("obsidian_vault"));
        // No mounts configured → also untouched, even for a local model.
        let empty = crate::config::Config::default();
        assert_eq!(
            apply_private_dirs_hint(Some("BASE".into()), &empty, true),
            Some("BASE".into())
        );
    }

    /// The real-world shape: a local-only Obsidian vault with a published
    /// subfolder shared with every model.
    fn cfg_with_nested_mounts() -> crate::config::Config {
        crate::config::Config {
            private_read_only_dirs: vec![
                crate::config::PrivateDir {
                    alias: "obsidian_vault".into(),
                    path: "/Users/x/Notes".into(),
                    exclude_dirs: vec![],
                    description: Some("diaries, finances, therapy notes".into()),
                    audience: crate::config::Audience::Local,
                },
                crate::config::PrivateDir {
                    alias: "public".into(),
                    path: "/Users/x/Notes/Public".into(),
                    exclude_dirs: vec![],
                    description: Some("published notes".into()),
                    audience: crate::config::Audience::All,
                },
            ],
            ..crate::config::Config::default()
        }
    }

    /// INVARIANT: a cloud prompt may name the shared mount and nothing else.
    /// Sharing one folder must not become a way to mention the private mount
    /// it happens to live inside.
    #[test]
    fn cloud_hint_names_shared_mounts_and_never_the_local_ones() {
        let cfg = cfg_with_nested_mounts();
        let out = apply_private_dirs_hint(Some("BASE".into()), &cfg, false).unwrap();

        assert!(out.contains("shared/public/"), "{out}");
        assert!(out.contains("published notes"), "{out}");
        for leaked in [
            "obsidian_vault",
            "private/",
            "diaries",
            "finances",
            "therapy",
            "/Users/x/Notes",
        ] {
            assert!(!out.contains(leaked), "leaked {leaked} to a cloud model: {out}");
        }
    }

    /// Regression: naming `shared/public/` to a provider that owns a shell
    /// (Codex) sent it to `rg shared/public` in its temp working directory,
    /// where the path does not exist — so it reported the notes unmounted and
    /// gave up without trying the tools that can actually reach them.
    #[test]
    fn hint_says_mount_paths_are_not_reachable_from_a_shell() {
        let cfg = cfg_with_nested_mounts();
        for model_is_local in [true, false] {
            let out = apply_private_dirs_hint(Some("BASE".into()), &cfg, model_is_local).unwrap();
            assert!(out.contains("not filesystem paths"), "{out}");
            assert!(out.contains("Shell commands cannot"), "{out}");
            assert!(out.contains("search_directory"), "{out}");
        }
    }

    #[test]
    fn local_hint_names_every_mount_with_its_own_prefix() {
        let cfg = cfg_with_nested_mounts();
        let out = apply_private_dirs_hint(Some("BASE".into()), &cfg, true).unwrap();
        assert!(out.contains("private/obsidian_vault/"), "{out}");
        assert!(out.contains("shared/public/"), "{out}");
    }

    /// With only local mounts configured, a cloud prompt stays byte-identical —
    /// the pre-existing behavior this change must not regress.
    #[test]
    fn the_tools_section_says_what_the_turns_tools_can_do() {
        let def = |name: &str| crate::types::builtin_tools().into_iter().find(|t| t.name == name).unwrap();
        // No tools, no section.
        assert_eq!(apply_tools_section(Some("base".into()), &[], &[]).as_deref(), Some("base"));
        // Tools: the section follows the prompt.
        let plain = apply_tools_section(Some("base".into()), &[def("read_file")], &[]).unwrap();
        assert!(plain.starts_with("base\n\n# Tools\n\n"), "{plain}");
        assert!(plain.contains("only through Alloy's tools"), "{plain}");
        // Only a turn that can start a VM thread hears of one.
        assert!(!plain.contains("spawn_vm_thread"), "{plain}");
        let vm = apply_tools_section(None, &[def("read_file"), def(crate::workspace::TOOL)], &[]).unwrap();
        assert!(vm.starts_with("# Tools") && vm.contains("`spawn_vm_thread` starts an agent"), "{vm}");
        assert!(!vm.contains("repositories it can work in"), "{vm}");
        // The App's repositories are named, so a chat needn't search for them.
        let repos: Vec<String> = (0..23).map(|i| format!("me/r{i}")).collect();
        let named = apply_tools_section(None, &[def(crate::workspace::TOOL)], &repos[..2]).unwrap();
        assert!(named.ends_with("most recently pushed first: `me/r0`, `me/r1`."), "{named}");
        let capped = apply_tools_section(None, &[def(crate::workspace::TOOL)], &repos).unwrap();
        assert!(capped.contains("`me/r19`, and 3 more.") && !capped.contains("me/r20"), "{capped}");
    }

    #[test]
    fn cloud_prompt_is_untouched_when_nothing_is_shared() {
        let cfg = cfg_with_mount(Some("secret notes"));
        assert_eq!(
            apply_private_dirs_hint(Some("BASE".into()), &cfg, false),
            Some("BASE".into())
        );
    }

    fn user_msg(content: &str) -> WireMessage {
        WireMessage {
            id: None,
            role: "user".into(),
            content: content.into(),
            attachments: vec![],
            sent_at: None,
        }
    }

    /// Only live turns count as activity; a finished session lingers for replay
    /// and must not keep an unattended machine from applying an update.
    #[test]
    fn streaming_count_ignores_sessions_kept_only_for_replay() {
        let sessions = SessionRegistry::new();
        assert_eq!(sessions.streaming_count(), 0);

        sessions.insert_test_session("live", "conv-a", "msg-a", "tok");
        sessions.insert_test_session("done", "conv-b", "msg-b", "tok");
        assert_eq!(sessions.streaming_count(), 2);

        sessions.get("done").unwrap().inner.lock().unwrap().status = SessionStatus::Complete;
        assert_eq!(sessions.streaming_count(), 1);

        sessions.get("live").unwrap().inner.lock().unwrap().status = SessionStatus::Error;
        assert_eq!(sessions.streaming_count(), 0);
    }

    /// The logs sit unencrypted beside a private vault, so the per-turn record
    /// must describe the turn without quoting any of it. Built from a session
    /// whose messages, tool arguments, and tool results all contain private
    /// material, none of which may survive into the record.
    #[test]
    fn a_turn_summary_records_metadata_without_conversation_content() {
        let sessions = SessionRegistry::new();
        sessions.insert_test_session("s", "conv", "msg", "tok");
        let session = sessions.get("s").unwrap();
        {
            let mut inner = session.inner.lock().unwrap();
            inner.tool_history.push(ToolHistoryEntry::Use {
                id: "t1".into(),
                name: "read_file".into(),
                input: json!({ "path": "private/obsidian/Etrade AAPL cost basis.md" }),
            });
            inner.tool_history.push(ToolHistoryEntry::Result {
                tool_use_id: "t1".into(),
                content: "AAPL 2000 shares, basis $123.45".into(),
                is_error: false,
            });
            inner.tool_history.push(ToolHistoryEntry::Use {
                id: "t2".into(),
                name: "read_file".into(),
                input: json!({ "path": "notes/Therapy.md" }),
            });
            inner.tool_history.push(ToolHistoryEntry::Use {
                id: "t3".into(),
                name: "web_fetch".into(),
                input: json!({ "url": "https://broker.example.com/account/9912" }),
            });
            inner.tool_history.push(ToolHistoryEntry::Result {
                tool_use_id: "t3".into(),
                content: "403 for https://broker.example.com/account/9912".into(),
                is_error: true,
            });
        }

        let params = StartParams {
            session_id: "s".into(),
            conversation_id: "conv".into(),
            assistant_message_id: None,
            model: "mlx/Qwen3.8-27B-MLX-4bit".into(),
            effort: None,
            messages: vec![user_msg("my bank balance is 12345"), user_msg("and?")],
            system_prompt: Some("secret system prompt".into()),
            is_first_message: false,
            user_message_content: "my bank balance is 12345".into(),
            invoke_skill: None,
            skip_persist: false,
            retry_connect: false,
            execution_policy: ExecutionPolicy::interactive(),
            threads: None,
            cloud_trust_only: false,
        };
        let usage = Usage {
            input_tokens: 900,
            output_tokens: 120,
            connection_retries: 2,
            ..Default::default()
        };

        let summary = turn_summary(
            "complete",
            &params,
            &session,
            "end_turn",
            "Your balance is $12,345 as of today.",
            Some(&usage),
            4_200,
        );

        // Useful metadata is present...
        assert_eq!(summary.provider, "mlx");
        assert_eq!(summary.model, "Qwen3.8-27B-MLX-4bit");
        assert_eq!(summary.messages, 2);
        assert_eq!(summary.tool_calls, 3, "every invocation counts");
        assert_eq!(
            summary.tool_names,
            vec!["read_file", "web_fetch"],
            "names only, de-duplicated, in call order"
        );
        assert_eq!(summary.failed_tools, vec!["web_fetch"]);
        assert_eq!(summary.content_shape, "prose");
        assert_eq!(summary.content_chars, 36);
        assert_eq!(summary.input_tokens, 900);
        assert_eq!(summary.connection_retries, 2);
        assert_eq!(summary.duration_ms, 4_200);

        // ...and nothing from the conversation itself is.
        let rendered = format!("{summary:?}");
        for private in [
            "bank balance",
            "12345",
            "12,345",
            "Etrade",
            "cost basis",
            "2000 shares",
            "123.45",
            "Therapy",
            "broker.example.com",
            "9912",
            "secret system prompt",
            "private/",
            "notes/",
            "https://",
        ] {
            assert!(!rendered.contains(private), "leaked {private}: {rendered}");
        }
    }

    #[test]
    fn strips_leading_slash_command_from_last_user_message() {
        let msgs = vec![user_msg("earlier"), user_msg("/flux-highlights\n\n# Body")];
        let out = strip_invocation_prefix(msgs, Some("flux-highlights"));
        assert_eq!(out[1].content, "# Body");
        assert_eq!(out[0].content, "earlier"); // earlier turns untouched

        // Bare command → empty content.
        let out = strip_invocation_prefix(vec![user_msg("/research")], Some("research"));
        assert_eq!(out[0].content, "");
    }

    #[test]
    fn strip_leaves_unrelated_or_partial_matches_alone() {
        // No invocation.
        let out = strip_invocation_prefix(vec![user_msg("/research foo")], None);
        assert_eq!(out[0].content, "/research foo");
        // Prefix not followed by whitespace (different skill) → untouched.
        let out = strip_invocation_prefix(vec![user_msg("/researchx foo")], Some("research"));
        assert_eq!(out[0].content, "/researchx foo");
    }

    #[test]
    fn invoked_skill_unknown_or_absent_leaves_prompt_unchanged() {
        let reg = skills_with("research", "x");
        // Unknown skill name → unchanged.
        assert_eq!(
            apply_invoked_skill(Some("BASE".into()), Some("nope"), &reg),
            Some("BASE".into())
        );
        // No invocation → unchanged.
        assert_eq!(
            apply_invoked_skill(Some("BASE".into()), None, &reg),
            Some("BASE".into())
        );
        // Blank name → unchanged.
        assert_eq!(
            apply_invoked_skill(Some("BASE".into()), Some("  "), &reg),
            Some("BASE".into())
        );
    }

    fn use_entry(id: &str, name: &str) -> ToolHistoryEntry {
        ToolHistoryEntry::Use {
            id: id.into(),
            name: name.into(),
            input: json!({ "q": id }),
        }
    }

    #[test]
    fn title_model_is_provider_appropriate() {
        use crate::config::{CliAdapter, ProviderConfig, ProviderKind};

        let provider =
            |id: &str, kind: ProviderKind, adapter, base_url: Option<&str>| ProviderConfig {
                id: id.into(),
                kind,
                adapter,
                base_url: base_url.map(str::to_string),
                api_key: String::new(),
                command: None,
                oauth_token: None,
                local: None,
            };
        let registry = ProviderRegistry::from_configs(&[
            provider(
                "openrouter",
                ProviderKind::OpenaiCompatible,
                None,
                Some("https://openrouter.ai/api/v1"),
            ),
            provider(
                "mlx",
                ProviderKind::OpenaiCompatible,
                None,
                Some("http://localhost:8000/v1"),
            ),
            provider(
                "subscription-claude",
                ProviderKind::Cli,
                Some(CliAdapter::Claude),
                None,
            ),
            provider(
                "work-codex",
                ProviderKind::Cli,
                Some(CliAdapter::Codex),
                None,
            ),
        ]);

        let (openrouter, model) = registry
            .resolve("openrouter/google/gemini-3.5-flash")
            .unwrap();
        assert_eq!(model, "google/gemini-3.5-flash");
        assert_eq!(openrouter.title_model(model), "anthropic/claude-haiku-4-5");

        let (mlx, model) = registry.resolve("mlx/Qwen3").unwrap();
        assert_eq!(mlx.title_model(model), "Qwen3");

        let (claude, model) = registry.resolve("subscription-claude/opus").unwrap();
        assert_eq!(claude.title_model(model), "haiku");

        let (codex, model) = registry.resolve("work-codex/gpt-5.4").unwrap();
        assert_eq!(codex.title_model(model), "default");
    }

    #[test]
    fn repeated_tool_use_id_updates_history_instead_of_adding_a_second_pill() {
        let registry = SessionRegistry::new();
        registry.insert_test_session("session", "conversation", "message", "token");
        let session = registry.get("session").unwrap();
        let sink = SessionToolSink {
            session: session.clone(),
            activity: Activity::new(),
        };

        sink.on_tool_use(&ToolCall {
            id: "search-1".into(),
            name: "web_search".into(),
            input: json!({}),
        });
        sink.on_tool_use(&ToolCall {
            id: "search-1".into(),
            name: "web_search".into(),
            input: json!({ "query": "R1811 connector map" }),
        });

        let inner = session.inner.lock().unwrap();
        assert_eq!(inner.tool_history.len(), 1);
        let ToolHistoryEntry::Use { input, .. } = &inner.tool_history[0] else {
            panic!("expected tool use")
        };
        assert_eq!(input, &json!({ "query": "R1811 connector map" }));
    }

    #[test]
    fn collect_pairs_results_and_sets_error_only_when_true() {
        let history = vec![
            use_entry("t1", "web_search"),
            ToolHistoryEntry::Result {
                tool_use_id: "t1".into(),
                content: "ok".into(),
                is_error: false,
            },
            use_entry("t2", "http_get"),
            ToolHistoryEntry::Result {
                tool_use_id: "t2".into(),
                content: "boom".into(),
                is_error: true,
            },
            // A Use with no matching Result (e.g. cancelled before completion).
            use_entry("t3", "read_file"),
        ];
        let out = collect_tool_uses(&history);
        assert_eq!(out.len(), 3, "one PersistedToolUse per Use entry");

        assert_eq!(out[0].tool_type, "web_search");
        assert_eq!(out[0].result.as_deref(), Some("ok"));
        assert_eq!(out[0].is_error, None, "success omits isError");

        assert_eq!(out[1].result.as_deref(), Some("boom"));
        assert_eq!(out[1].is_error, Some(true), "error sets isError=true");

        assert_eq!(out[2].result, None, "unpaired use has no result");
        assert_eq!(out[2].is_error, None);
    }

    #[test]
    fn collect_truncates_result_to_500_chars() {
        let history = vec![
            use_entry("t1", "http_get"),
            ToolHistoryEntry::Result {
                tool_use_id: "t1".into(),
                content: "x".repeat(1200),
                is_error: false,
            },
        ];
        let out = collect_tool_uses(&history);
        assert_eq!(out[0].result.as_deref().unwrap().chars().count(), 500);
    }

    #[test]
    fn collect_empty_history_is_empty() {
        assert!(collect_tool_uses(&[]).is_empty());
    }

    // The persisted YAML keys must match the frontend `ToolUse` interface
    // (type/input/result/isError) or the pills won't re-render on reload.
    #[test]
    fn persisted_shape_uses_frontend_keys() {
        let history = vec![
            use_entry("t1", "http_get"),
            ToolHistoryEntry::Result {
                tool_use_id: "t1".into(),
                content: "boom".into(),
                is_error: true,
            },
        ];
        let yaml = serde_yaml::to_string(&collect_tool_uses(&history)).unwrap();
        assert!(yaml.contains("type: http_get"), "got:\n{yaml}");
        assert!(yaml.contains("isError: true"), "got:\n{yaml}");
        assert!(yaml.contains("result: boom"), "got:\n{yaml}");
        assert!(yaml.contains("input:"), "got:\n{yaml}");
        // Success case must omit isError entirely (not isError: false).
        let ok = vec![
            use_entry("t2", "web_search"),
            ToolHistoryEntry::Result {
                tool_use_id: "t2".into(),
                content: "fine".into(),
                is_error: false,
            },
        ];
        let yaml_ok = serde_yaml::to_string(&collect_tool_uses(&ok)).unwrap();
        assert!(
            !yaml_ok.contains("isError"),
            "success should omit isError:\n{yaml_ok}"
        );
    }
}
