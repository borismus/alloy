//! Tool registry + dispatch.
//!
//! Mirrors the surface of [src/services/tools/registry.ts](src/services/tools/registry.ts):
//! takes a ToolCall, dispatches to the right executor, returns a ToolResult.
//! Server-side equivalent — file I/O against the vault, no Tauri plugins.

pub mod conversation_privacy;
pub mod files;
pub mod http;
pub mod modified;
pub mod mounts;
pub mod search;
pub mod skills;
pub mod tasks;
pub mod websearch;

use std::sync::Arc;

use serde_json::Value;

use crate::config::Config;
use crate::providers::ProviderRegistry;
use crate::skill_registry::SkillRegistry;
use crate::types::{ToolCall, ToolResult};
use crate::vault::Vault;

pub struct ToolContext {
    pub message_id: Option<String>,
    pub conversation_id: Option<String>,
    /// Present only for a turn in an ordinary chat, which may start background
    /// threads (`spawn_thread`). A thread's own turns, scheduled tasks and other
    /// programmatic turns leave it `None`, so they cannot.
    pub thread: Option<crate::threads::ThreadCaller>,
    /// True when the model driving this tool loop runs on local/trusted hardware
    /// (see `crate::local::model_is_local`). Decides which read-only mounts are
    /// readable — `private/<alias>/` needs it, `shared/<alias>/` does not (see
    /// [`mounts::resolve_for`]) — and gates private-network web fetches, which
    /// cloud models are denied outright.
    pub model_is_local: bool,
    /// Limits inherited from the parent turn. Most tools ignore this; subagent
    /// spawning uses it so task runs can have a larger but still bounded pool.
    pub execution_policy: crate::execution_policy::ExecutionPolicy,
    /// Set once this turn has read `memory.md`. A write that would sharply
    /// shrink hand-curated memory is trusted only from a caller that has
    /// actually seen the revision it is replacing — see
    /// [`files::review_memory_write`](crate::tools::files::review_memory_write).
    pub memory_read_this_turn: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set once this turn has read local-only material: a `private/` mount, or a
    /// conversation already marked as carrying such material. The conversation
    /// this turn belongs to is then marked too, so the record cannot become a
    /// cloud-readable copy of what only local models were trusted to see.
    pub private_read_this_turn: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl ToolContext {
    /// Record that this turn touched local-only material.
    pub fn mark_private_read(&self) {
        self.private_read_this_turn
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether this turn touched local-only material.
    pub fn read_private_this_turn(&self) -> bool {
        self.private_read_this_turn
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

pub struct ToolRegistry {
    pub config: Arc<Config>,
    pub vault: Arc<Vault>,
    pub providers: ProviderRegistry,
    pub skills: Arc<SkillRegistry>,
    /// Where workspace threads run (`crate::workspace`). Tests swap in a fake.
    pub sandbox: Arc<dyn crate::workspace::Sandbox>,
}

impl ToolRegistry {
    pub fn new(
        config: Arc<Config>,
        vault: Arc<Vault>,
        providers: ProviderRegistry,
        skills: Arc<SkillRegistry>,
    ) -> Self {
        Self {
            config,
            vault,
            providers,
            skills,
            sandbox: crate::workspace::sandbox::apple_container(),
        }
    }

    /// Execute a tool call against the registered builtin tools. Returns a
    /// ToolResult — never panics; errors become `is_error: true`.
    pub async fn execute(self: &Arc<Self>, call: &ToolCall, ctx: &ToolContext) -> ToolResult {
        let result = match call.name.as_str() {
            "web_search" => websearch::execute(self, &call.input).await,
            "web_fetch" | "http_get" => http::execute_fetch(ctx, &call.input).await,
            "read_file" => files::execute_read(self, ctx, &call.input).await,
            "write_file" => files::execute_write(self, ctx, &call.input).await,
            "list_directory" => files::execute_list_directory(self, ctx, &call.input).await,
            "append_to_note" => files::execute_append_to_note(self, ctx, &call.input).await,
            "search_directory" => search::execute(self, ctx, &call.input).await,
            "use_skill" => skills::execute(&self.skills, &call.input).await,
            "spawn_thread" => crate::threads::execute_tool(self, ctx, &call.input).await,
            "delegate_coding" => crate::workspace::execute_tool(self, ctx, &call.input).await,
            "create_scheduled_task" => tasks::execute(self, &call.input).await,
            "update_scheduled_task" => tasks::execute_update(self, &call.input).await,
            other => Err(format!("Tool not implemented: {}", other)),
        };
        match result {
            Ok(content) => ToolResult {
                tool_use_id: call.id.clone(),
                content,
                is_error: None,
            },
            Err(msg) => ToolResult {
                tool_use_id: call.id.clone(),
                content: msg,
                is_error: Some(true),
            },
        }
    }
}

/// Extract a string field from a tool input object.
pub(crate) fn input_string<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input.get(key).and_then(|v| v.as_str())
}

/// Read a non-negative integer arg that may arrive as a JSON number or a
/// stringified number (models vary in how they encode tool args).
pub(crate) fn input_usize(input: &Value, key: &str) -> Option<usize> {
    input.get(key).and_then(|v| {
        v.as_u64()
            .map(|n| n as usize)
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
    })
}

/// Read a boolean arg that may arrive as a JSON bool or a "true"/"false" string.
pub(crate) fn input_bool(input: &Value, key: &str) -> Option<bool> {
    input.get(key).and_then(|v| {
        v.as_bool()
            .or_else(|| v.as_str().map(|s| s.eq_ignore_ascii_case("true")))
    })
}
