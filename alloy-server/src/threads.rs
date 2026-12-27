//! Background threads: the `spawn_thread` tool.
//!
//! A thread is an ordinary conversation that a model starts from a chat. It is
//! written to `conversations/` like any other, with `parentId`, `threadStatus`
//! (`running`, `done` or `failed`) and `threadHost` in its header, and it runs
//! as a normal streaming session, so the conversation list, the running dot,
//! Stop and the Claude Code MCP bridge all work for it unchanged. The tool
//! returns the thread's link at once. When the thread ends, a short summary
//! and the link are appended to the conversation that started it, which starts
//! no model turn there.
//!
//! The brief is the thread's first message and all it is given: a link to its
//! parent, never the parent's history. A thread has every tool but
//! `spawn_thread`, runs at most [`TIMEOUT`], and at most [`MAX_RUNNING`] run at
//! once on a server. A thread this host left `running` when it stopped is
//! marked failed at the next start ([`spawn_recovery`]).
//!
//! Trust never grows across a thread: one started by a cloud conversation on a
//! local model runs with cloud access, and one a local conversation wants on a
//! cloud model is only proposed. The brief is the one path from a local
//! conversation to the cloud, so the user approves exactly that text first
//! (`routes::proposal`).

use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, RwLock,
    },
    time::Duration,
};

use serde::Deserialize;
use serde_json::Value;
use tokio::sync::broadcast;

use crate::{
    execution_policy::ExecutionPolicy,
    live_config::LiveConfig,
    providers::WireMessage,
    routes::models::ModelCache,
    streaming::{self, Session, SessionEvent, SessionRegistry, SessionStatus, StartParams},
    tools::{input_string, ToolContext, ToolRegistry},
    vault::Vault,
    vault_writer::{self, NewThread},
};

/// Threads one server runs at once.
pub const MAX_RUNNING: usize = 3;
/// How long a thread may run before it is stopped and marked failed.
pub const TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// How long a recast waits after the chat's reply before changing the
/// conversation, so the app has taken in the reply first.
const RECAST_SETTLE: Duration = Duration::from_millis(500);
/// How long a stopped thread gets to record what it had before it is marked.
const STOP_GRACE: Duration = Duration::from_secs(30);

/// What a tool result says when a thread waits for the user's approval. The
/// proposal is recognised on the persisted tool call by this prefix.
pub fn proposal_result(model: &str) -> String {
    format!("Proposed a thread on {model}.")
}

/// A message id in the client's format (`msg-` and four hex digits).
pub fn new_message_id() -> String {
    format!("msg-{}", &uuid::Uuid::new_v4().simple().to_string()[..4])
}

/// A conversation id in the client's format: `YYYY-MM-DD-HHMM-hash`.
fn new_conversation_id() -> String {
    let now = chrono::Local::now();
    format!(
        "{}-{}",
        now.format("%Y-%m-%d-%H%M"),
        &uuid::Uuid::new_v4().simple().to_string()[..4]
    )
}

/// Lets a chat turn start threads. Present only on ordinary chat turns.
#[derive(Clone)]
pub struct ThreadCaller {
    pub runtime: Arc<ThreadRuntime>,
    /// The calling conversation's model: a thread's default model.
    pub parent_model: String,
}

/// A thread to start.
pub struct ThreadSpec {
    pub parent_id: String,
    pub title: String,
    pub brief: String,
    pub model: String,
    /// Run with cloud access whatever the model is.
    pub cloud_trust_only: bool,
    /// The brief may carry local-only material; mark the thread private. The
    /// parent's own mark is checked as well.
    pub private: bool,
    /// Run it as a workspace, in a VM (`crate::workspace`).
    pub workspace: Option<crate::workspace::WorkspaceHeader>,
    /// The level the spawning model asked for, already checked
    /// (`ThreadRuntime::check_effort`). Without one the thread takes its
    /// parent's level, if its own model has it, else the model's default.
    pub effort: Option<String>,
}

/// A thread that has started.
pub struct Started {
    pub id: String,
    /// `conversations/<file stem>`, for a `[[...]]` link.
    pub path: String,
}

/// What became of a VM thread asked for.
pub enum Spawned {
    /// It started as a conversation of its own.
    Thread(Started),
    /// The chat itself becomes the VM thread once its reply ends.
    Recast,
}

/// A thread's first turn, as `ThreadRuntime::launch` starts it.
struct Launch {
    message_id: String,
    content: String,
    model: String,
    effort: Option<String>,
    system_prompt: Option<String>,
    runs_locally: bool,
    cloud_trust_only: bool,
    workspace: bool,
}

/// What a recast chat shows where it became a VM thread.
/// Mirrored in src/utils/vmThread.ts, which shows the brief after it.
pub const RECAST_NOTICE: &str = "Moved to a VM thread.";

/// How a thread ended.
#[derive(Debug, PartialEq)]
enum Outcome {
    Done,
    /// The turn failed and recorded its own error in the thread.
    Errored(String),
    /// The thread was cut short: stopped, timed out or interrupted. Nothing in
    /// the thread says so yet.
    CutShort(String),
}

/// One server's threads: the running set, the limit and the timeout.
pub struct ThreadRuntime {
    vault: Arc<Vault>,
    sessions: SessionRegistry,
    live: Arc<LiveConfig>,
    model_cache: Arc<ModelCache>,
    self_base_url: Arc<RwLock<Option<String>>>,
    host: Arc<String>,
    running: Mutex<HashSet<String>>,
    /// Threads started and not yet finished (tests wait on this).
    pub(crate) unsettled: AtomicUsize,
    timeout: Duration,
}

impl std::fmt::Debug for ThreadRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThreadRuntime")
            .field("running", &self.running.lock().unwrap().len())
            .finish_non_exhaustive()
    }
}

impl ThreadRuntime {
    pub fn new(
        vault: Arc<Vault>,
        sessions: SessionRegistry,
        live: Arc<LiveConfig>,
        model_cache: Arc<ModelCache>,
        self_base_url: Arc<RwLock<Option<String>>>,
        host: Arc<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            vault,
            sessions,
            live,
            model_cache,
            self_base_url,
            host,
            running: Mutex::new(HashSet::new()),
            unsettled: AtomicUsize::new(0),
            timeout: TIMEOUT,
        })
    }

    /// Start a thread and return at once; it runs in the background.
    pub async fn spawn(self: &Arc<Self>, spec: ThreadSpec) -> Result<Started, String> {
        let snapshot = self.live.snapshot();
        snapshot.providers.resolve(&spec.model)?;
        let id = new_conversation_id();
        {
            let mut running = self.running.lock().unwrap();
            if running.len() >= MAX_RUNNING {
                return Err(format!(
                    "{MAX_RUNNING} threads are already running. Wait for one to finish before \
                     starting another."
                ));
            }
            running.insert(id.clone());
        }
        let started = self.start(&id, spec).await;
        if started.is_err() {
            self.running.lock().unwrap().remove(&id);
        }
        started
    }

    /// Start a VM thread. From a chat's first reply the chat itself becomes
    /// the thread, so one request makes one conversation; otherwise it is a
    /// conversation of its own, as `spawn` makes.
    pub async fn spawn_vm(self: &Arc<Self>, spec: ThreadSpec) -> Result<Spawned, String> {
        if self.can_recast(&spec.parent_id).await {
            self.recast(spec).await.map(|()| Spawned::Recast)
        } else {
            self.spawn(spec).await.map(Spawned::Thread)
        }
    }

    /// Whether `id` is a chat on its first exchange: one message from the
    /// user, not a thread itself, and not already becoming one.
    async fn can_recast(&self, id: &str) -> bool {
        if self.running.lock().unwrap().contains(id) {
            return false;
        }
        let Ok(file) = vault_writer::find_conversation_file(&self.vault, id).await else { return false };
        let Some(header) = read_header(&file) else { return false };
        if header.thread_status.is_some() || header.workspace.is_some() {
            return false;
        }
        matches!(vault_writer::user_message_count(&self.vault, id).await, Ok(1))
    }

    /// Turn chat `spec.parent_id` into the VM thread: once its turn has
    /// ended, its header becomes a VM thread's, the brief is added after a
    /// notice, and the agent's first turn runs in it.
    async fn recast(self: &Arc<Self>, spec: ThreadSpec) -> Result<(), String> {
        let snapshot = self.live.snapshot();
        snapshot.providers.resolve(&spec.model)?;
        let workspace = spec.workspace.clone().ok_or("only a VM thread can take over its chat")?;
        let id = spec.parent_id.clone();
        {
            let mut running = self.running.lock().unwrap();
            if running.len() >= MAX_RUNNING {
                return Err(format!(
                    "{MAX_RUNNING} threads are already running. Wait for one to finish before \
                     starting another."
                ));
            }
            running.insert(id.clone());
        }
        self.unsettled.fetch_add(1, Ordering::SeqCst);
        let runtime = self.clone();
        tokio::spawn(async move {
            // The chat's reply, which asked for this, is saved first.
            let waited = tokio::time::Instant::now();
            while runtime.sessions.is_streaming(&id) && waited.elapsed() < TIMEOUT {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            // Let the app take in the reply before the conversation changes.
            tokio::time::sleep(RECAST_SETTLE).await;
            if let Err(e) = runtime.take_over(&id, spec, &workspace).await {
                tracing::warn!("chat {id} couldn't become a VM thread: {e}");
                let _ = vault_writer::set_thread_status(&runtime.vault, &id, "failed").await;
                let _ = vault_writer::append_notice(&runtime.vault, &id, "log", &e, false).await;
                runtime.running.lock().unwrap().remove(&id);
            }
            runtime.unsettled.fetch_sub(1, Ordering::SeqCst);
        });
        Ok(())
    }

    async fn take_over(
        self: &Arc<Self>,
        id: &str,
        spec: ThreadSpec,
        workspace: &crate::workspace::WorkspaceHeader,
    ) -> Result<(), String> {
        let snapshot = self.live.snapshot();
        let file = vault_writer::find_conversation_file(&self.vault, id).await.map_err(|e| e.to_string())?;
        let requested = spec.effort.clone().or_else(|| read_header(&file).and_then(|h| h.effort));
        let effort = self
            .model_cache
            .effort_for_or_discover(&spec.model, requested.as_deref(), &snapshot.config)
            .await;
        let message_id = new_message_id();
        let brief = spec.brief.trim().to_string();
        vault_writer::recast_into_vm_thread(
            &self.vault,
            id,
            vault_writer::Recast {
                model: &spec.model,
                host: &self.host,
                private: spec.private,
                workspace,
                effort: effort.as_deref(),
                notice: RECAST_NOTICE,
                message_id: &message_id,
                brief: &brief,
            },
        )
        .await
        .map_err(|e| format!("Couldn't make this chat a VM thread: {e}"))?;
        if let Err(e) = vault_writer::update_title(&self.vault, id, &spec.title).await {
            tracing::warn!("chat {id}: couldn't retitle it as its VM thread: {e}");
        }
        self.launch(
            id,
            Launch {
                message_id,
                content: brief,
                model: spec.model,
                effort,
                system_prompt: None,
                runs_locally: false,
                cloud_trust_only: true,
                workspace: true,
            },
        )
        .await
    }

    /// `effort` as a spawn tool's argument: `None` when it's left out, or an
    /// error naming `model`'s levels when it isn't one of them.
    pub async fn check_effort(&self, model: &str, effort: Option<&str>) -> Result<Option<String>, String> {
        let Some(effort) = effort.map(str::trim).filter(|e| !e.is_empty()) else { return Ok(None) };
        let levels = self.model_cache.efforts_or_discover(model, &self.live.snapshot().config).await;
        if levels.iter().any(|level| level == effort) {
            Ok(Some(effort.to_string()))
        } else if levels.is_empty() {
            Err(format!("{model} has no effort levels: leave effort out."))
        } else {
            Err(format!("{effort} isn't an effort level of {model}. Use one of: {}.", levels.join(", ")))
        }
    }

    async fn start(self: &Arc<Self>, id: &str, spec: ThreadSpec) -> Result<Started, String> {
        let parent_file = vault_writer::find_conversation_file(&self.vault, &spec.parent_id)
            .await
            .map_err(|e| format!("The conversation starting this thread isn't saved yet: {e}"))?;
        let snapshot = self.live.snapshot();
        let runs_locally = crate::local::model_is_local(&snapshot.config, &spec.model);
        // The file name carries the parent's title, which a cloud model wasn't
        // shown when the brief was approved: link it by id alone (the client
        // resolves either).
        let parent_link = if runs_locally {
            conversation_path(&parent_file)
        } else {
            format!("conversations/{}", spec.parent_id)
        };
        let private = spec.private
            || crate::tools::conversation_privacy::is_marked_private(&parent_file);
        // The app saves the parent, with its effort, before its turn starts.
        let requested = spec.effort.clone().or_else(|| read_header(&parent_file).and_then(|h| h.effort));
        let effort = self
            .model_cache
            .effort_for_or_discover(&spec.model, requested.as_deref(), &snapshot.config)
            .await;

        let message_id = new_message_id();
        let content = format!(
            "{}\n\n---\nStarted as a thread from [[{parent_link}]].",
            spec.brief.trim()
        );
        let file = vault_writer::create_thread_conversation(
            &self.vault,
            NewThread {
                id,
                title: &spec.title,
                model: &spec.model,
                parent_id: &spec.parent_id,
                host: &self.host,
                private,
                message_id: &message_id,
                content: &content,
                workspace: spec.workspace.as_ref(),
                effort: effort.as_deref(),
            },
        )
        .await
        .map_err(|e| format!("Couldn't create the thread's conversation: {e}"))?;
        let path = conversation_path(&file);

        self.launch(
            id,
            Launch {
                message_id,
                content,
                model: spec.model.clone(),
                effort,
                system_prompt: Some(system_prompt(&self.vault, &snapshot.tools.skills, &path, &parent_link)),
                runs_locally,
                cloud_trust_only: spec.cloud_trust_only,
                workspace: spec.workspace.is_some(),
            },
        )
        .await?;
        Ok(Started { id: id.to_string(), path })
    }

    /// Start a thread's first turn in conversation `id`, which already holds
    /// its first message, and watch it to its end in the background.
    async fn launch(self: &Arc<Self>, id: &str, l: Launch) -> Result<(), String> {
        let snapshot = self.live.snapshot();
        let params = StartParams {
            session_id: format!("thread-{id}"),
            conversation_id: id.to_string(),
            assistant_message_id: Some(new_message_id()),
            model: l.model.clone(),
            effort: l.effort,
            messages: vec![WireMessage {
                id: Some(l.message_id),
                role: "user".into(),
                content: l.content.clone(),
                attachments: Vec::new(),
                sent_at: Some(chrono::Local::now().format("%a, %b %-d, %Y, %-I:%M %p").to_string()),
            }],
            system_prompt: l.system_prompt,
            // The title is the one the model gave; don't replace it.
            is_first_message: false,
            user_message_content: l.content,
            invoke_skill: None,
            skip_persist: false,
            retry_connect: false,
            execution_policy: ExecutionPolicy::thread(&snapshot.config.task_execution, l.runs_locally),
            // A thread cannot start threads.
            threads: None,
            cloud_trust_only: l.cloud_trust_only,
        };
        let self_base_url = self.self_base_url.read().ok().and_then(|u| u.clone());
        let session = match streaming::start_session(
            &self.sessions,
            snapshot.providers.clone(),
            self.vault.clone(),
            snapshot.tools.clone(),
            self.model_cache.clone(),
            snapshot.config.compaction,
            self_base_url,
            params,
        ) {
            Ok(session) => session,
            Err(e) => {
                let _ = vault_writer::set_thread_status(&self.vault, id, "failed").await;
                return Err(format!("Couldn't start the thread: {e}"));
            }
        };

        let child = Child { id: id.to_string() };
        // A workspace's turn ends itself at its own limit.
        let timeout = if l.workspace { self.timeout.max(crate::workspace::THREAD_TIMEOUT) } else { self.timeout };
        self.unsettled.fetch_add(1, Ordering::SeqCst);
        let runtime = self.clone();
        tokio::spawn(async move {
            let outcome = runtime.supervise(&session, timeout).await;
            runtime.finish(&child, outcome).await;
            runtime.unsettled.fetch_sub(1, Ordering::SeqCst);
        });
        Ok(())
    }

    /// Wait for the thread's turn to end, stopping it at the timeout.
    async fn supervise(&self, session: &Session, timeout: Duration) -> Outcome {
        match tokio::time::timeout(timeout, turn_end(session)).await {
            Ok(outcome) => outcome,
            Err(_) => {
                let _ = session.cancel.send(true);
                // Let the turn record what it had before the thread is marked.
                let _ = tokio::time::timeout(STOP_GRACE, turn_end(session)).await;
                Outcome::CutShort(format!("Timed out after {} minutes.", timeout.as_secs() / 60))
            }
        }
    }

    /// Record how a thread ended and free its slot. The parent isn't told: the
    /// thread's status shows in the list, and the user reads it there.
    async fn finish(&self, child: &Child, outcome: Outcome) {
        let status = if outcome == Outcome::Done { "done" } else { "failed" };
        if let Err(e) = vault_writer::set_thread_status(&self.vault, &child.id, status).await {
            tracing::warn!("thread {}: couldn't record status {status}: {e}", child.id);
        }
        if let Outcome::CutShort(reason) = &outcome {
            if let Err(e) = vault_writer::append_notice(&self.vault, &child.id, "log", reason, false).await {
                tracing::warn!("thread {}: couldn't record why it stopped: {e}", child.id);
            }
        }
        self.running.lock().unwrap().remove(&child.id);
        tracing::info!("thread {} {status}", child.id);
    }

    /// Mark the threads this host left running as failed. Run once at startup,
    /// before any thread can start; one that is running is never touched.
    pub async fn recover_interrupted(&self) -> anyhow::Result<usize> {
        let dir = self.vault.resolve("conversations")?;
        let mut entries = match tokio::fs::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(_) => return Ok(0),
        };
        let mut recovered = 0;
        while let Some(entry) = entries.next_entry().await? {
            let file = entry.path();
            if file.extension().and_then(|e| e.to_str()) != Some("yaml") {
                continue;
            }
            let Some(header) = read_header(&file) else { continue };
            let (Some("running"), Some(host)) = (header.thread_status.as_deref(), header.thread_host.as_deref()) else {
                continue;
            };
            if host != self.host.as_str() || self.running.lock().unwrap().contains(&header.id) {
                continue;
            }
            let child = Child { id: header.id };
            tracing::warn!("thread {} was interrupted; marking it failed", child.id);
            if header.workspace.is_some() {
                crate::workspace::stop(&self.live.snapshot().tools.sandbox, &child.id).await;
            }
            self.finish(&child, Outcome::CutShort("Interrupted: Alloy stopped while this thread was running.".into()))
                .await;
            recovered += 1;
        }
        Ok(recovered)
    }
}

/// Run [`ThreadRuntime::recover_interrupted`] in the background, then sweep
/// idle VM threads now and every few hours: Alloy can stay open for weeks.
pub fn spawn_recovery(runtime: Arc<ThreadRuntime>) {
    tokio::spawn(async move {
        if let Err(e) = runtime.recover_interrupted().await {
            tracing::warn!("interrupted-thread recovery failed: {e}");
        }
        let mut every = tokio::time::interval(std::time::Duration::from_secs(6 * 60 * 60));
        loop {
            every.tick().await;
            let snapshot = runtime.live.snapshot();
            crate::workspace::sweep(&snapshot.config, &snapshot.tools.sandbox).await;
        }
    });
}

struct Child {
    id: String,
}

/// `conversations/<file stem>` for a conversation file.
fn conversation_path(file: &std::path::Path) -> String {
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    format!("conversations/{stem}")
}

/// Wait for a session's terminal event.
async fn turn_end(session: &Session) -> Outcome {
    let mut rx = {
        let inner = session.inner.lock().unwrap();
        match inner.status {
            SessionStatus::Complete => {
                drop(inner);
                return completed(session);
            }
            SessionStatus::Error => {
                return Outcome::Errored(inner.error_message.clone().unwrap_or_default());
            }
            // Subscribed under the lock the session's status changes under, so
            // the terminal event can't slip in between.
            SessionStatus::Streaming => session.subscribe(),
        }
    };
    loop {
        match rx.recv().await {
            Ok(SessionEvent::Complete { .. }) => return completed(session),
            Ok(SessionEvent::Error { message, .. }) => return Outcome::Errored(message),
            Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => {
                return Outcome::Errored("The thread ended without a result.".into());
            }
        }
    }
}

/// A completed turn is done unless the user stopped it.
fn completed(session: &Session) -> Outcome {
    if *session.cancel.borrow() {
        Outcome::CutShort("Stopped.".into())
    } else {
        Outcome::Done
    }
}

/// The thread's system prompt. Mirrors `buildSystemPrompt` in
/// [src/services/skills/registry.ts](src/services/skills/registry.ts), which
/// builds a chat's in the client; a thread has no client to build it.
fn system_prompt(
    vault: &Vault,
    skills: &crate::skill_registry::SkillRegistry,
    path: &str,
    parent_link: &str,
) -> String {
    let mut prompt = format!(
        "Current date: {}\n\
         Each user message begins with the local time it was sent, in brackets. Use these to \
         tell how much time has passed between messages. Don't include such timestamps in your \
         replies.\n\n",
        chrono::Local::now().format("%A, %B %-d, %Y")
    );
    if let Ok(memory) = std::fs::read_to_string(vault.root().join("memory.md")) {
        if !memory.trim().is_empty() {
            prompt += &format!("# Memory\n\n{}\n\n", memory.trim());
        }
    }
    prompt += &format!(
        "# Current Conversation\n\n\
         This conversation's path is: `{path}`\n\
         When writing notes with provenance markers, use: `&[[{path}]]`\n\n\
         # Background Thread\n\n\
         You are running as a background thread, started from another conversation \
         (`{parent_link}`) to do the task in the first message. Nobody is watching while you \
         work, so don't stop to ask questions: make reasonable assumptions, say what they were, \
         and finish the task. Begin your final reply with one or two sentences summing up the \
         outcome: the user reads it here.\n\n"
    );
    let summaries = skills.summaries();
    if !summaries.is_empty() {
        prompt += "# Available Skills\n\n\
                   These are Alloy skills, not files on disk and not part of any skill library of \
                   your own. The only way to load one is the `use_skill` tool (it may appear as \
                   `alloy.use_skill` or `mcp__alloy__use_skill`). When a request matches a skill, \
                   call `use_skill` with its name and follow the instructions it returns. Never \
                   look for SKILL.md files with a shell or file search, and never conclude a skill \
                   is unavailable without calling `use_skill`.\n\n";
        for (name, description) in summaries {
            prompt += &format!("- **{name}**: {description}\n");
        }
        prompt += "\n";
    }
    prompt
}

#[derive(Deserialize)]
pub(crate) struct Header {
    id: String,
    #[serde(rename = "threadStatus")]
    thread_status: Option<String>,
    #[serde(rename = "threadHost")]
    thread_host: Option<String>,
    pub workspace: Option<crate::workspace::WorkspaceHeader>,
    /// The conversation's chosen effort level.
    pub effort: Option<String>,
}

/// A conversation's metadata, from the block before `messages:`.
pub(crate) fn read_header(file: &std::path::Path) -> Option<Header> {
    use std::io::Read;
    let mut buf = vec![0u8; 4096];
    let n = std::fs::File::open(file).ok()?.read(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf[..n]);
    let block = text.split("\nmessages:").next()?;
    serde_yaml::from_str(block).ok()
}

/// Models a thread may use: the calling conversation's, the default, and the
/// user's favorites.
pub async fn allowed_models(registry: &ToolRegistry, parent_model: &str) -> Vec<String> {
    let mut models = vec![parent_model.to_string()];
    models.extend(registry.config.default_model.clone());
    // Favorites are read fresh: the server's config snapshot leaves them out,
    // as only the client uses them otherwise.
    if let Ok(text) = tokio::fs::read_to_string(registry.vault.root().join("config.yaml")).await {
        if let Ok(raw) = crate::config::parse_raw_config(&text) {
            models.extend(raw.favorite_models.unwrap_or_default());
        }
    }
    let mut seen = HashSet::new();
    models.retain(|m| seen.insert(m.clone()));
    models
}

/// The `model` parameter's description for one turn: the ids it may name,
/// each marked local or cloud. A model can't pick a model it isn't told about
/// (asked for "a Claude session", a local model started another local one).
pub fn model_choices(config: &crate::config::Config, parent_model: &str, allowed: &[String]) -> String {
    let list = allowed
        .iter()
        .map(|m| {
            let place = if crate::local::model_is_local(config, m) { "local" } else { "cloud" };
            let current = if m == parent_model { ", this conversation's model" } else { "" };
            format!("`{m}` ({place}{current})")
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Optional exact provider/model id for the thread. Omit it to use this conversation's \
         model, `{parent_model}`. When the user names a model or family (Claude, GPT, Gemini, \
         Qwen...), pass the matching id from this list, which is the only one allowed: {list}."
    )
}

/// The tools a chat turn may use, with `spawn_thread`'s model choices filled in.
pub async fn chat_tools(registry: &ToolRegistry, parent_model: &str) -> Vec<crate::types::ToolDefinition> {
    let allowed = allowed_models(registry, parent_model).await;
    let mut tools = crate::types::builtin_tools();
    if let Some(spawn) = tools.iter_mut().find(|t| t.name == "spawn_thread") {
        if let Some(model) = spawn.input_schema.properties.get_mut("model") {
            model.description = model_choices(&registry.config, parent_model, &allowed);
        }
    }
    if crate::workspace::can_run(registry).await.is_err() {
        tools.retain(|t| t.name != crate::workspace::TOOL);
    } else if let Some(spawn) = tools.iter_mut().find(|t| t.name == crate::workspace::TOOL) {
        if let Some(model) = spawn.input_schema.properties.get_mut("model") {
            model.description = crate::workspace::model_choices(registry, parent_model).await;
        }
    }
    tools
}

/// The `spawn_thread` tool.
pub async fn execute_tool(
    registry: &Arc<ToolRegistry>,
    ctx: &ToolContext,
    input: &Value,
) -> Result<String, String> {
    let Some(caller) = ctx.thread.as_ref() else {
        return Err("spawn_thread is only available in an ordinary chat, not in a thread or a \
                    scheduled task."
            .into());
    };
    let parent_id = ctx
        .conversation_id
        .as_deref()
        .and_then(|c| c.strip_prefix("conversations/"))
        .ok_or("spawn_thread needs a conversation to start from.")?;
    let required = |key: &str| {
        input_string(input, key)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("Missing required parameter: {key}"))
    };
    let title = required("title")?;
    let brief = required("brief")?;
    let model = input_string(input, "model")
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(&caller.parent_model)
        .to_string();
    let allowed = allowed_models(registry, &caller.parent_model).await;
    if !allowed.contains(&model) {
        return Err(format!(
            "{model} isn't available for threads. Use this conversation's model, the default \
             model or a favorite: {}.",
            allowed.join(", ")
        ));
    }

    let effort = caller.runtime.check_effort(&model, input_string(input, "effort")).await?;

    let parent_is_local = ctx.model_is_local;
    let thread_is_local = crate::local::model_is_local(&registry.config, &model);
    if parent_is_local && !thread_is_local {
        // The brief would carry this local conversation's material to the
        // cloud: the user approves exactly this text first.
        return Ok(format!(
            "{} It has NOT been started: the brief would go to a cloud model, so the user will \
             review it in this conversation and approve or reject it. Tell them it's waiting for \
             their approval.",
            proposal_result(&model)
        ));
    }
    let started = caller
        .runtime
        .spawn(ThreadSpec {
            parent_id: parent_id.to_string(),
            title,
            brief,
            model: model.clone(),
            cloud_trust_only: !parent_is_local,
            private: ctx.read_private_this_turn(),
            workspace: None,
            effort,
        })
        .await?;
    Ok(format!(
        "Started thread [[{}]] on {model}. It runs in the background, and its result stays in the \
         thread. Give the user the link.",
        started.path
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, ProviderConfig, ProviderKind};
    use crate::live_config::ConfigSnapshot;
    use crate::providers::{ChatMessage, Provider, ProviderRegistry, StreamRequest, StreamResult};
    use crate::skill_registry::SkillRegistry;
    use crate::types::ToolCall;
    use async_trait::async_trait;
    use serde_json::json;

    /// What the test provider does with a turn.
    #[derive(Clone)]
    enum Script {
        Answer(&'static str),
        Fail,
        /// Run until stopped, then end the way most providers end a stopped turn.
        UntilStopped,
        /// Call `read_file` on this path, then answer with what it returned.
        Read(&'static str),
    }

    struct ScriptedProvider {
        script: Script,
        /// Tool names offered on the first request.
        offered: Arc<Mutex<Vec<String>>>,
        /// Everything the first request sent, system prompt included.
        sent: Arc<Mutex<String>>,
        /// The effort each request ran at, in order.
        efforts: Arc<Mutex<Vec<Option<String>>>>,
    }

    #[async_trait]
    impl Provider for ScriptedProvider {
        async fn stream(&self, mut req: StreamRequest) -> anyhow::Result<StreamResult> {
            self.efforts.lock().unwrap().push(req.effort.clone());
            {
                let mut offered = self.offered.lock().unwrap();
                if offered.is_empty() {
                    *offered = req.tools.iter().map(|t| t.name.clone()).collect();
                    *self.sent.lock().unwrap() = format!("{:?}", req.messages);
                }
            }
            let answer = |content: String| StreamResult {
                content,
                usage: None,
                stop_reason: "end_turn".into(),
                tool_calls: vec![],
            };
            match &self.script {
                Script::Answer(text) => Ok(answer(text.to_string())),
                Script::Fail => anyhow::bail!("upstream exploded"),
                Script::UntilStopped => {
                    while !*req.cancel.borrow() {
                        req.cancel.changed().await?;
                    }
                    Ok(answer("partial work".into()))
                }
                Script::Read(path) => match req.messages.last() {
                    Some(ChatMessage::Tool { content, .. }) => Ok(answer(format!("read: {content}"))),
                    _ => Ok(StreamResult {
                        content: String::new(),
                        usage: None,
                        stop_reason: "tool_use".into(),
                        tool_calls: vec![ToolCall {
                            id: "call-1".into(),
                            name: "read_file".into(),
                            input: json!({ "path": path }),
                        }],
                    }),
                },
            }
        }

        async fn generate_title(&self, _: &str, _: &str, _: &str) -> String {
            String::new()
        }
    }

    struct Harness {
        dir: tempfile::TempDir,
        runtime: Arc<ThreadRuntime>,
        tools: Arc<ToolRegistry>,
        offered: Arc<Mutex<Vec<String>>>,
        sent: Arc<Mutex<String>>,
        efforts: Arc<Mutex<Vec<Option<String>>>>,
    }

    const HOST: &str = "this-host";

    /// A vault with one parent conversation, `parent`, on `cloud/model`; `mlx`
    /// is a local provider. Both resolve to the scripted provider.
    fn harness(script: Script, timeout: Duration) -> Harness {
        let dir = tempfile::tempdir().unwrap();
        let conversations = dir.path().join("conversations");
        std::fs::create_dir_all(&conversations).unwrap();
        std::fs::create_dir_all(dir.path().join("notes")).unwrap();
        std::fs::write(dir.path().join("notes/plan.md"), "the plan is tea").unwrap();
        std::fs::write(
            conversations.join("parent-planning.yaml"),
            "id: parent\ntitle: Planning\nmodel: cloud/model\ncreated: x\nupdated: x\nmessages:\n- id: m1\n  role: user\n  content: the parent's own history\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("config.yaml"),
            "version: 2\nproviders: []\nfavoriteModels:\n- cloud/favorite\n- mlx/q\n",
        )
        .unwrap();

        let offered = Arc::new(Mutex::new(Vec::new()));
        let sent = Arc::new(Mutex::new(String::new()));
        let efforts = Arc::new(Mutex::new(Vec::new()));
        let provider: crate::providers::ProviderArc = Arc::new(ScriptedProvider {
            script,
            offered: offered.clone(),
            sent: sent.clone(),
            efforts: efforts.clone(),
        });
        let providers = ProviderRegistry::from_test_providers(&[
            ("cloud", provider.clone()),
            ("mlx", provider),
        ]);
        let config = Arc::new(Config {
            providers: vec![ProviderConfig {
                id: "cloud".into(),
                kind: ProviderKind::OpenaiCompatible,
                adapter: None,
                base_url: Some("https://openrouter.ai/api/v1".into()),
                api_key: String::new(),
                command: None,
                oauth_token: None,
                local: None,
            }, ProviderConfig {
                id: "mlx".into(),
                kind: ProviderKind::OpenaiCompatible,
                adapter: None,
                base_url: Some("http://localhost:8000/v1".into()),
                api_key: String::new(),
                command: None,
                oauth_token: None,
                local: Some(true),
            }],
            ..Config::default()
        });
        let vault = Arc::new(Vault::new(dir.path().to_path_buf()).unwrap());
        let tools = Arc::new(ToolRegistry::new(
            config.clone(),
            vault.clone(),
            providers.clone(),
            Arc::new(SkillRegistry::new()),
        ));
        let live = Arc::new(LiveConfig::new(ConfigSnapshot {
            config,
            providers,
            tools: tools.clone(),
        }));
        let runtime = ThreadRuntime {
            vault,
            sessions: SessionRegistry::new(),
            live,
            model_cache: Arc::new(ModelCache::new()),
            self_base_url: Arc::new(RwLock::new(None)),
            host: Arc::new(HOST.into()),
            running: Mutex::new(HashSet::new()),
            unsettled: AtomicUsize::new(0),
            timeout,
        };
        Harness { dir, runtime: Arc::new(runtime), tools, offered, sent, efforts }
    }

    impl Harness {
        fn ctx(&self, model: &str, model_is_local: bool) -> ToolContext {
            ToolContext {
                message_id: Some("m2".into()),
                conversation_id: Some("conversations/parent".into()),
                thread: Some(ThreadCaller {
                    runtime: self.runtime.clone(),
                    parent_model: model.into(),
                }),
                model_is_local,
                execution_policy: ExecutionPolicy::interactive(),
                memory_read_this_turn: Default::default(),
                private_read_this_turn: Default::default(),
            }
        }

        async fn call(&self, ctx: &ToolContext, input: Value) -> crate::types::ToolResult {
            let call = ToolCall { id: "t1".into(), name: "spawn_thread".into(), input };
            self.tools.execute(&call, ctx).await
        }

        /// Wait until every started thread has ended and been reported.
        async fn settle(&self) {
            for _ in 0..400 {
                if self.runtime.unsettled.load(Ordering::SeqCst) == 0 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("threads did not settle");
        }

        fn conversation(&self, id: &str) -> serde_yaml::Value {
            let dir = self.dir.path().join("conversations");
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().to_string();
                if name.ends_with(".yaml") && (name == format!("{id}.yaml") || name.starts_with(&format!("{id}-"))) {
                    return serde_yaml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
                }
            }
            panic!("no conversation {id}");
        }

        fn thread_ids(&self) -> Vec<String> {
            std::fs::read_dir(self.dir.path().join("conversations"))
                .unwrap()
                .filter_map(|e| {
                    let path = e.unwrap().path();
                    let text = std::fs::read_to_string(&path).ok()?;
                    let value: serde_yaml::Value = serde_yaml::from_str(&text).ok()?;
                    value.get("parentId")?;
                    Some(value["id"].as_str()?.to_string())
                })
                .collect()
        }

        fn messages(&self, id: &str) -> Vec<serde_yaml::Value> {
            self.conversation(id)["messages"].as_sequence().unwrap().clone()
        }
    }

    fn started_id(result: &crate::types::ToolResult) -> String {
        assert_ne!(result.is_error, Some(true), "{}", result.content);
        let link = result.content.split("[[conversations/").nth(1).unwrap();
        link.split('-').take(5).collect::<Vec<_>>().join("-")
    }

    /// `key` with `efforts` and `default`, as discovery lists it.
    fn leveled(key: &str, efforts: &[&str], default: Option<&str>) -> crate::routes::models::ModelInfo {
        crate::routes::models::ModelInfo {
            key: key.into(),
            name: key.into(),
            provider: None,
            local: false,
            supports_images: None,
            supports_pdfs: false,
            max_pdf_bytes: None,
            context_window: None,
            context_window_source: None,
            input_per_1m: None,
            output_per_1m: None,
            efforts: efforts.iter().map(|e| e.to_string()).collect(),
            default_effort: default.map(str::to_string),
        }
    }

    #[tokio::test]
    async fn a_thread_runs_at_the_level_asked_for_else_its_parents_else_its_default() {
        let h = harness(Script::Answer("done"), TIMEOUT);
        h.runtime.model_cache.set_provider(
            "cloud",
            vec![
                // Auto where nothing is chosen, as Claude Code.
                leveled("cloud/model", &["low", "medium", "high"], None),
                leveled("cloud/favorite", &["low", "high"], Some("low")),
            ],
            Duration::from_secs(3600),
        );
        // The parent was saved at Medium before its turn started.
        let parent = h.dir.path().join("conversations/parent-planning.yaml");
        let text = std::fs::read_to_string(&parent).unwrap();
        std::fs::write(&parent, text.replace("model: cloud/model\n", "model: cloud/model\neffort: medium\n")).unwrap();
        let ctx = h.ctx("cloud/model", false);
        let start = |input: Value| async { started_id(&h.call(&ctx, input).await) };

        let id = start(json!({ "title": "Same model", "brief": "Go" })).await;
        h.settle().await;
        assert_eq!(h.conversation(&id)["effort"].as_str(), Some("medium"), "the parent's level");

        let id = start(json!({ "title": "Asked for", "brief": "Go", "effort": "high" })).await;
        h.settle().await;
        assert_eq!(h.conversation(&id)["effort"].as_str(), Some("high"), "the level asked for");

        // The favorite has no Medium: its own default.
        let id = start(json!({ "title": "Other model", "brief": "Go", "model": "cloud/favorite" })).await;
        h.settle().await;
        assert_eq!(h.conversation(&id)["effort"].as_str(), Some("low"), "the model's default");

        // Each first turn ran at the level its file keeps.
        let ran = h.efforts.lock().unwrap().clone();
        assert_eq!(ran, vec![Some("medium".into()), Some("high".into()), Some("low".into())]);

        // A level the model doesn't have starts nothing and says what it has.
        let wrong = h.call(&ctx, json!({ "title": "Wrong", "brief": "Go", "effort": "ultra" })).await;
        assert_eq!(wrong.is_error, Some(true));
        assert!(wrong.content.contains("Use one of: low, medium, high."), "{}", wrong.content);
        let none = h.call(&ctx, json!({ "title": "None", "brief": "Go", "model": "mlx/q", "effort": "high" })).await;
        assert_eq!(none.is_error, Some(true));
        assert!(none.content.contains("mlx/q has no effort levels"), "{}", none.content);
        assert_eq!(h.thread_ids().len(), 3);
    }

    #[tokio::test]
    async fn a_thread_runs_with_alloy_tools_and_posts_nothing_back() {
        let h = harness(Script::Read("notes/plan.md"), TIMEOUT);
        let result = h
            .call(&h.ctx("cloud/model", false), json!({ "title": "Check the plan", "brief": "Read notes/plan.md" }))
            .await;
        let id = started_id(&result);
        assert!(result.content.contains("Started thread [[conversations/"), "{}", result.content);
        h.settle().await;

        let thread = h.conversation(&id);
        assert_eq!(thread["parentId"].as_str(), Some("parent"));
        assert_eq!(thread["threadStatus"].as_str(), Some("done"));
        assert_eq!(thread["threadHost"].as_str(), Some(HOST));
        assert_eq!(thread["title"].as_str(), Some("Check the plan"));
        assert_eq!(thread["model"].as_str(), Some("cloud/model"));
        let messages = h.messages(&id);
        // The brief is the first message, with a link to the parent (by id:
        // this thread runs on a cloud model) and nothing of its history.
        let brief = messages[0]["content"].as_str().unwrap();
        assert!(brief.starts_with("Read notes/plan.md"), "{brief}");
        assert!(brief.contains("[[conversations/parent]]"), "{brief}");
        assert!(!brief.contains("own history"), "{brief}");
        // It called read_file and got the note.
        assert_eq!(messages[1]["content"].as_str(), Some("read: the plan is tea"));

        // Every tool but spawn_thread, read_file among them.
        let offered = h.offered.lock().unwrap().clone();
        assert!(offered.contains(&"read_file".to_string()), "{offered:?}");
        assert!(!offered.contains(&"spawn_thread".to_string()), "{offered:?}");
        assert!(!offered.contains(&"spawn_subagent".to_string()), "{offered:?}");

        // Nothing was posted in the parent: the result stays in the thread.
        assert_eq!(h.messages("parent").len(), 1);
        assert!(h.runtime.running.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failed_thread_is_marked_failed() {
        let h = harness(Script::Fail, TIMEOUT);
        let id = started_id(&h.call(&h.ctx("cloud/model", false), json!({ "title": "T", "brief": "B" })).await);
        h.settle().await;
        assert_eq!(h.conversation(&id)["threadStatus"].as_str(), Some("failed"));
        // The turn recorded its own error in the thread.
        let thread = h.messages(&id);
        assert!(thread[1]["error"].as_str().unwrap().contains("upstream exploded"));
        assert_eq!(h.messages("parent").len(), 1);
    }

    #[tokio::test]
    async fn stopping_a_thread_marks_it_failed() {
        let h = harness(Script::UntilStopped, TIMEOUT);
        let id = started_id(&h.call(&h.ctx("cloud/model", false), json!({ "title": "T", "brief": "B" })).await);
        // The client's Stop button stops the thread's session like any other.
        while h.runtime.sessions.get(&format!("thread-{id}")).is_none() {
            tokio::task::yield_now().await;
        }
        assert!(streaming::stop_session(&h.runtime.sessions, &format!("thread-{id}")).is_some());
        h.settle().await;

        assert_eq!(h.conversation(&id)["threadStatus"].as_str(), Some("failed"));
        let thread = h.messages(&id);
        assert_eq!(thread.last().unwrap()["role"].as_str(), Some("log"));
        assert_eq!(thread.last().unwrap()["content"].as_str(), Some("Stopped."));
        assert_eq!(h.messages("parent").len(), 1);
    }

    #[tokio::test]
    async fn a_thread_that_runs_too_long_is_stopped_and_marked_failed() {
        let h = harness(Script::UntilStopped, Duration::from_millis(100));
        let id = started_id(&h.call(&h.ctx("cloud/model", false), json!({ "title": "T", "brief": "B" })).await);
        h.settle().await;
        assert_eq!(h.conversation(&id)["threadStatus"].as_str(), Some("failed"));
        let thread = h.messages(&id);
        let last = thread.last().unwrap();
        assert_eq!(last["role"].as_str(), Some("log"));
        assert!(last["content"].as_str().unwrap().starts_with("Timed out after"));
        assert_eq!(h.messages("parent").len(), 1);
    }

    #[tokio::test]
    async fn no_more_than_three_threads_run_at_once() {
        let h = harness(Script::UntilStopped, TIMEOUT);
        let ctx = h.ctx("cloud/model", false);
        let mut ids = Vec::new();
        for i in 0..MAX_RUNNING {
            ids.push(started_id(&h.call(&ctx, json!({ "title": format!("T{i}"), "brief": "B" })).await));
        }
        let refused = h.call(&ctx, json!({ "title": "T4", "brief": "B" })).await;
        assert_eq!(refused.is_error, Some(true));
        assert!(refused.content.contains("3 threads are already running"), "{}", refused.content);
        assert_eq!(h.thread_ids().len(), MAX_RUNNING, "a refused thread creates nothing");

        // Once one ends, another may start.
        while h.runtime.sessions.get(&format!("thread-{}", ids[0])).is_none() {
            tokio::task::yield_now().await;
        }
        streaming::stop_session(&h.runtime.sessions, &format!("thread-{}", ids[0]));
        while h.runtime.running.lock().unwrap().len() == MAX_RUNNING {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        started_id(&h.call(&ctx, json!({ "title": "T5", "brief": "B" })).await);
        let still_running = h.runtime.running.lock().unwrap().clone();
        for id in still_running {
            while h.runtime.sessions.get(&format!("thread-{id}")).is_none() {
                tokio::task::yield_now().await;
            }
            streaming::stop_session(&h.runtime.sessions, &format!("thread-{id}"));
        }
        h.settle().await;
    }

    #[tokio::test]
    async fn after_a_restart_this_hosts_running_threads_are_marked_failed() {
        let h = harness(Script::Answer("unused"), TIMEOUT);
        let conversations = h.dir.path().join("conversations");
        let thread = |id: &str, status: &str, host: &str| {
            format!(
                "id: {id}\ntitle: T\nmodel: cloud/model\ncreated: x\nupdated: x\nparentId: parent\n\
                 threadStatus: {status}\nthreadHost: {host}\nmessages:\n- id: m1\n  role: user\n  content: B\n"
            )
        };
        std::fs::write(conversations.join("mine-t.yaml"), thread("mine", "running", HOST)).unwrap();
        std::fs::write(conversations.join("other-t.yaml"), thread("other", "running", "other-host")).unwrap();
        std::fs::write(conversations.join("old-t.yaml"), thread("old", "done", HOST)).unwrap();

        assert_eq!(h.runtime.recover_interrupted().await.unwrap(), 1);

        assert_eq!(h.conversation("mine")["threadStatus"].as_str(), Some("failed"));
        assert_eq!(h.messages("mine").last().unwrap()["role"].as_str(), Some("log"));
        // Another machine's thread may still be running there.
        assert_eq!(h.conversation("other")["threadStatus"].as_str(), Some("running"));
        assert_eq!(h.conversation("old")["threadStatus"].as_str(), Some("done"));
        assert_eq!(h.messages("parent").len(), 1, "nothing is posted in the parent");
    }

    #[tokio::test]
    async fn a_local_conversation_only_proposes_a_cloud_thread() {
        let h = harness(Script::Answer("done"), TIMEOUT);
        let result = h
            .call(&h.ctx("mlx/q", true), json!({ "title": "T", "brief": "secret B", "model": "cloud/favorite" }))
            .await;
        assert_ne!(result.is_error, Some(true), "{}", result.content);
        assert!(result.content.starts_with(&proposal_result("cloud/favorite")), "{}", result.content);
        assert!(result.content.contains("NOT been started"));
        assert!(h.thread_ids().is_empty(), "nothing leaves before the user approves");

        // Local to local, and cloud to cloud, start straight away.
        started_id(&h.call(&h.ctx("mlx/q", true), json!({ "title": "T", "brief": "B" })).await);
        started_id(&h.call(&h.ctx("cloud/model", false), json!({ "title": "T", "brief": "B", "model": "cloud/favorite" })).await);
        h.settle().await;
    }

    #[tokio::test]
    async fn only_the_conversations_model_the_default_or_a_favorite_is_allowed() {
        let h = harness(Script::Answer("done"), TIMEOUT);
        let refused = h
            .call(&h.ctx("cloud/model", false), json!({ "title": "T", "brief": "B", "model": "cloud/expensive" }))
            .await;
        assert_eq!(refused.is_error, Some(true));
        assert!(refused.content.contains("isn't available for threads"), "{}", refused.content);
        assert!(h.thread_ids().is_empty());

        let ctx = ToolContext { thread: None, ..h.ctx("cloud/model", false) };
        let not_chat = h.call(&ctx, json!({ "title": "T", "brief": "B" })).await;
        assert_eq!(not_chat.is_error, Some(true));
        assert!(not_chat.content.contains("only available in an ordinary chat"));
    }

    /// A cloud conversation's thread on a local model gets cloud access: it
    /// can't read a private conversation, while a local conversation's can.
    #[tokio::test]
    async fn a_thread_never_has_more_access_than_its_parent() {
        let h = harness(Script::Read("conversations/secret-notes.yaml"), TIMEOUT);
        std::fs::write(
            h.dir.path().join("conversations/secret-notes.yaml"),
            "id: secret\nmodel: mlx/q\ncreated: x\nupdated: x\nprivate: true\nmessages: []\n",
        )
        .unwrap();

        let from_cloud = started_id(&h.call(&h.ctx("cloud/model", false), json!({ "title": "T", "brief": "B", "model": "mlx/q" })).await);
        h.settle().await;
        let reply = h.messages(&from_cloud)[1]["content"].as_str().unwrap().to_string();
        assert!(!reply.contains("private: true"), "{reply}");

        let from_local = started_id(&h.call(&h.ctx("mlx/q", true), json!({ "title": "T", "brief": "B" })).await);
        h.settle().await;
        let reply = h.messages(&from_local)[1]["content"].as_str().unwrap().to_string();
        assert!(reply.contains("private: true"), "{reply}");
        // What it read was private. Nothing of it goes back to the parent, so
        // the parent stays as it was.
        assert_eq!(h.conversation(&from_local)["private"].as_bool(), Some(true));
        assert_eq!(h.conversation("parent")["private"].as_bool(), None);
    }

    /// Asked for "a Claude session", a local model started another local one:
    /// the tool never said which ids it could pick. Now each turn is told.
    #[tokio::test]
    async fn a_chat_is_told_which_models_a_thread_may_use() {
        let h = harness(Script::Answer("done"), TIMEOUT);
        let tools = chat_tools(&h.tools, "mlx/q").await;
        let spawn = tools.iter().find(|t| t.name == "spawn_thread").unwrap();
        let choices = &spawn.input_schema.properties["model"].description;
        assert!(choices.contains("`mlx/q` (local, this conversation's model)"), "{choices}");
        assert!(choices.contains("`cloud/favorite` (cloud)"), "{choices}");
        assert_eq!(choices.matches("`mlx/q`").count(), 2, "once in the list, once as the default to omit: {choices}");
        assert!(!choices.contains("expensive"), "{choices}");
        // Everything else is the ordinary catalog, but spawn_vm_thread, which
        // this vault hasn't set up.
        assert_eq!(tools.len(), crate::types::builtin_tools().len() - 1);
        assert!(!tools.iter().any(|t| t.name == crate::workspace::TOOL));
    }

    /// The cloud model was approved to see the brief, not the title of the
    /// local conversation it came from, which the parent's file name carries.
    #[tokio::test]
    async fn a_cloud_thread_is_not_told_its_parents_title() {
        let h = harness(Script::Answer("done"), TIMEOUT);
        let spec = |model: &str| ThreadSpec {
            parent_id: "parent".into(),
            title: "Look it up".into(),
            brief: "Find the answer".into(),
            model: model.into(),
            cloud_trust_only: true,
            private: false,
            workspace: None,
            effort: None,
        };
        let cloud = h.runtime.spawn(spec("cloud/favorite")).await.unwrap();
        h.settle().await;
        let sent = h.sent.lock().unwrap().clone();
        assert!(sent.contains("[[conversations/parent]]"), "{sent}");
        assert!(!sent.to_lowercase().contains("planning"), "{sent}");
        let brief = h.messages(&cloud.id)[0]["content"].as_str().unwrap().to_string();
        assert!(!brief.contains("planning"), "{brief}");

        // A local thread links to it by name, as before.
        let local = h.runtime.spawn(spec("mlx/q")).await.unwrap();
        h.settle().await;
        let brief = h.messages(&local.id)[0]["content"].as_str().unwrap().to_string();
        assert!(brief.contains("[[conversations/parent-planning]]"), "{brief}");
    }

    /// Two notices appended at once used to each write the conversation back
    /// with only their own, so one was lost.
    #[tokio::test]
    async fn notices_appended_together_are_all_kept() {
        let h = harness(Script::Answer("done"), TIMEOUT);
        let notices = (0..20).map(|i| {
            let vault = h.runtime.vault.clone();
            tokio::spawn(async move {
                vault_writer::append_notice(&vault, "parent", "assistant", &format!("notice {i}"), false)
                    .await
                    .unwrap()
            })
        });
        for notice in notices.collect::<Vec<_>>() {
            notice.await.unwrap();
        }
        assert_eq!(h.messages("parent").len(), 21);
    }
}
