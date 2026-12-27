//! Vault writer: append assistant messages to conversation YAML and update
//! titles. Mirrors [server/vault-writer.ts](server/vault-writer.ts) so the
//! Tauri client's file watcher picks up changes in the same shape.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use serde::{Deserialize, Serialize};
use serde_yaml::Value;
use tokio::fs;

use crate::{compaction::NewCompacted, providers::Usage, vault::Vault};

#[derive(Debug, Serialize, Deserialize, Clone)]
struct Conversation {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    model: String,
    created: String,
    updated: String,
    /// Set once a turn in this conversation read local-only material. Declared
    /// before `messages` so it serializes into the file header, where
    /// `conversation_privacy::is_marked_private` can find it with a short read
    /// rather than parsing a large conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    private: Option<bool>,
    /// Background-thread metadata (see `crate::threads`), declared before
    /// `messages` for the same reason as `private`: the client's conversation
    /// list and the restart recovery read only the top of the file.
    #[serde(rename = "parentId", default, skip_serializing_if = "Option::is_none")]
    parent_id: Option<String>,
    #[serde(rename = "threadStatus", default, skip_serializing_if = "Option::is_none")]
    thread_status: Option<String>,
    #[serde(rename = "threadHost", default, skip_serializing_if = "Option::is_none")]
    thread_host: Option<String>,
    /// A workspace thread's VM settings (see `crate::workspace`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace: Option<Value>,
    /// The chosen effort level. Before `messages`, so a thread started from
    /// this conversation finds it in the header (`threads::read_header`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    #[serde(default)]
    messages: Vec<Value>,
    // Preserve any other fields (memory_version, lastCompactedAt, etc.).
    #[serde(flatten)]
    extra: serde_yaml::Mapping,
}

/// One tool invocation persisted onto an assistant message. Mirrors the
/// frontend `ToolUse` interface in [src/types/index.ts](src/types/index.ts) so
/// the YAML round-trips into `Message.toolUse` and the pills re-render on reload.
#[derive(Debug, Clone, Serialize)]
pub struct PersistedToolUse {
    #[serde(rename = "type")]
    pub tool_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(rename = "isError", skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

pub struct AssistantWrite {
    pub conversation_id: String,
    pub assistant_message_id: String,
    pub content: String,
    /// Present when the turn failed. Persisting this on the same assistant
    /// record as partial content and tool history keeps the failure atomic.
    pub error: Option<String>,
    pub failure_kind: Option<&'static str>,
    /// Provider-supplied reasoning streamed before a failure or a Stop, kept as
    /// salvage. Only those turns carry it; it is never sent back to a model.
    pub partial_reasoning: Option<String>,
    /// Present when the turn produced a real answer but had to stop short (for
    /// example because it filled its context budget). Stored as a stable code so
    /// the UI owns the wording; absence means an ordinary complete answer.
    pub incomplete_reason: Option<String>,
    pub usage: Option<Usage>,
    /// A compaction summary to insert at its boundary in the same write.
    pub compacted: Option<NewCompacted>,
    /// Tool calls/results observed this turn, persisted so pills survive reload.
    pub tool_use: Vec<PersistedToolUse>,
    /// True when this turn read a `private/` mount or an already-marked
    /// conversation. Marks the conversation so cloud models cannot read back
    /// what only local models were trusted to see.
    pub contains_private: bool,
}

/// Append an assistant message to the conversation file. When `w.compacted` is
/// set, the compacted summary message is inserted at its boundary (immediately
/// before the anchor message) in the SAME read-modify-write, so the client's
/// file watcher only sees one change at completion (no mid-stream reload) and
/// there's no second racing write.
pub async fn append_assistant_message(vault: &Vault, w: AssistantWrite) -> anyhow::Result<()> {
    let _lock = lock_conversation(vault, &w.conversation_id).await;
    let file_path = find_conversation_file(vault, &w.conversation_id).await?;
    let text = fs::read_to_string(&file_path).await?;
    let mut conversation: Conversation = serde_yaml::from_str(&text)?;

    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    // Insert the compacted summary message (if any) before its anchor message,
    // and stamp lastCompactedAt. Done before appending the assistant reply so
    // the new reply still lands at the end.
    if let Some(nc) = w.compacted {
        insert_compacted_message(&mut conversation, nc, &now);
    }

    let mut msg = serde_yaml::Mapping::new();
    msg.insert(Value::String("id".into()), Value::String(w.assistant_message_id));
    msg.insert(Value::String("role".into()), Value::String("assistant".into()));
    msg.insert(Value::String("timestamp".into()), Value::String(now.clone()));
    msg.insert(Value::String("content".into()), Value::String(w.content));
    let msg_failed = w.error.is_some();
    if let Some(error) = w.error {
        msg.insert(Value::String("error".into()), Value::String(error));
    }
    if let Some(kind) = w.failure_kind {
        msg.insert(Value::String("failureKind".into()), Value::String(kind.into()));
    }
    if let Some(reasoning) = w.partial_reasoning {
        msg.insert(
            Value::String("partialReasoning".into()),
            Value::String(reasoning),
        );
    }
    if let Some(reason) = w.incomplete_reason {
        msg.insert(Value::String("incompleteReason".into()), Value::String(reason));
    }
    if let Some(usage) = w.usage {
        msg.insert(
            Value::String("usage".into()),
            serde_yaml::to_value(usage).unwrap_or(Value::Null),
        );
    }
    if !w.tool_use.is_empty() {
        msg.insert(
            Value::String("toolUse".into()),
            serde_yaml::to_value(&w.tool_use).unwrap_or(Value::Null),
        );
    }
    conversation.messages.push(Value::Mapping(msg));
    conversation.updated = now;
    // A thread's later turns, the replies in it, say how it stands now. Its
    // first run is `running` until it ends, and `threads` records how.
    if conversation.thread_status.as_deref().is_some_and(|status| status != "running") {
        let status = if msg_failed { "failed" } else { "done" };
        conversation.thread_status = Some(status.into());
    }
    // Sticky: a conversation that has held private material keeps holding it,
    // so later ordinary turns must never clear the mark.
    if w.contains_private {
        conversation.private = Some(true);
    }

    let yaml = serde_yaml::to_string(&conversation)?;
    write_atomic(&file_path, &yaml).await?;

    tracing::info!(
        "vault_writer: appended assistant message to {}",
        file_path.file_name().unwrap_or_default().to_string_lossy()
    );
    Ok(())
}

/// Insert a `compacted` summary message immediately before its anchor message
/// (the first retained message) and stamp `lastCompactedAt`. If the anchor id is
/// missing or not found, the summary is dropped (it was still used for this
/// turn's send; the next turn regenerates it) and a warning is logged.
fn insert_compacted_message(conversation: &mut Conversation, nc: NewCompacted, now: &str) {
    let Some(anchor_id) = nc.anchor_id.as_deref() else {
        tracing::warn!("compaction: no anchor id; not persisting compacted message");
        return;
    };
    let pos = conversation.messages.iter().position(|m| {
        m.as_mapping()
            .and_then(|map| map.get(Value::String("id".into())))
            .and_then(|v| v.as_str())
            == Some(anchor_id)
    });
    let Some(pos) = pos else {
        tracing::warn!(
            "compaction: anchor id {} not found; not persisting compacted message",
            anchor_id
        );
        return;
    };

    let mut cmap = serde_yaml::Mapping::new();
    cmap.insert(
        Value::String("id".into()),
        Value::String(format!("compact-{}", chrono::Utc::now().timestamp_millis())),
    );
    cmap.insert(Value::String("role".into()), Value::String("compacted".into()));
    cmap.insert(Value::String("timestamp".into()), Value::String(now.to_string()));
    cmap.insert(Value::String("content".into()), Value::String(nc.content));
    conversation.messages.insert(pos, Value::Mapping(cmap));

    conversation.extra.insert(
        Value::String("lastCompactedAt".into()),
        Value::String(now.to_string()),
    );
    tracing::info!("compaction: inserted compacted message before {}", anchor_id);
}

/// Write via a unique temp file + rename so a reader never observes a partially
/// written conversation. A failed turn persists content, tool history, and its
/// error in one record; a torn write would strand that turn mid-file. The temp
/// name never ends in `.yaml`, so listing/search skip it while it exists.
/// Hold while reading, changing and writing back one conversation, so two
/// writers in this server (two threads reporting to the same parent, a reply
/// and a proposal decision) can't each write a copy missing the other's change.
/// The client writes files itself and isn't covered.
async fn lock_conversation(vault: &Vault, conversation_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
    static LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> =
        LazyLock::new(Default::default);
    let key = vault.root().join(conversation_id);
    let lock = LOCKS.lock().unwrap().entry(key).or_default().clone();
    lock.lock_owned().await
}

async fn write_atomic(path: &Path, contents: &str) -> anyhow::Result<()> {
    let temp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    fs::write(&temp, contents).await?;
    if let Err(e) = fs::rename(&temp, path).await {
        let _ = fs::remove_file(&temp).await;
        return Err(e.into());
    }
    Ok(())
}

/// Update the conversation title and rename the file to include a slug.
pub async fn update_title(vault: &Vault, conversation_id: &str, new_title: &str) -> anyhow::Result<()> {
    let _lock = lock_conversation(vault, conversation_id).await;
    let file_path = find_conversation_file(vault, conversation_id).await?;
    let text = fs::read_to_string(&file_path).await?;
    let mut conversation: Conversation = serde_yaml::from_str(&text)?;

    conversation.title = Some(new_title.to_string());
    conversation.updated = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    let new_filename = generate_filename(conversation_id, Some(new_title));
    let new_path = file_path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("conversation file has no parent"))?
        .join(new_filename);

    let yaml = serde_yaml::to_string(&conversation)?;
    write_atomic(&new_path, &yaml).await?;

    if new_path != file_path {
        let _ = fs::remove_file(&file_path).await;
        // Builds before 0.5.14 wrote a Markdown preview beside each conversation.
        let _ = fs::remove_file(file_path.with_extension("md")).await;
    }

    tracing::info!("vault_writer: updated title to \"{}\"", new_title);
    Ok(())
}

/// What a model proposed on a tool call, as persisted: a change to memory.md
/// or a skill (the target path and the full proposed text), or a thread on a
/// cloud model started from a local one (the exact brief that would leave).
#[derive(Debug, PartialEq)]
pub enum ProposalKind {
    File { path: String, content: String },
    Thread { title: String, brief: String, model: String, effort: Option<String> },
    Workspace { title: String, brief: String, model: String, repo: Option<String>, effort: Option<String> },
}

/// A persisted proposal and the user's decision, if any.
pub struct Proposal {
    pub kind: ProposalKind,
    pub decision: Option<String>,
}

/// The proposal `tool` holds, if its result says it was proposed: not a write
/// from before proposals existed, not a no-op, and not a thread that started
/// straight away.
fn proposal_kind(tool: &Value) -> Option<ProposalKind> {
    let name = tool.get("type").and_then(Value::as_str)?;
    let input = tool.get("input")?;
    let field = |key: &str| input.get(key).and_then(Value::as_str).map(str::to_string);
    let result = tool.get("result").and_then(Value::as_str).unwrap_or("");
    // The level the model asked for, checked when it was proposed.
    let effort_field = || field("effort").map(|e| e.trim().to_string()).filter(|e| !e.is_empty());
    if name == "spawn_thread" || name.ends_with("__spawn_thread") {
        // Trimmed as `spawn_thread` trims them, or a model given with a stray
        // space wouldn't match the result that names it.
        let model = field("model")?.trim().to_string();
        let brief = field("brief").filter(|b| !b.trim().is_empty())?;
        if !result.starts_with(&crate::threads::proposal_result(&model)) {
            return None;
        }
        let title = field("title").unwrap_or_default().trim().to_string();
        return Some(ProposalKind::Thread { title, brief, model, effort: effort_field() });
    }
    if crate::workspace::is_tool(name) {
        // The model may be left to its default; the result names it.
        let model = crate::workspace::proposed_model(result)?;
        let brief = field("brief").filter(|b| !b.trim().is_empty())?;
        let title = field("title").unwrap_or_default().trim().to_string();
        let repo = field("repo").map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
        return Some(ProposalKind::Workspace { title, brief, model, repo, effort: effort_field() });
    }
    let path = proposed_path(tool)?;
    Some(ProposalKind::File { path, content: field("content")? })
}

/// The vault path of a `write_file` whose result says it was proposed (not a
/// write from before proposals existed, and not a no-op), if `tool` is one.
fn proposed_path(tool: &Value) -> Option<String> {
    let is_write = tool
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t == "write_file" || t.ends_with("__write_file"));
    let path = tool
        .get("input")
        .and_then(|i| i.get("path"))
        .and_then(Value::as_str)
        .map(|p| p.trim().trim_start_matches("./").replace('\\', "/"))?;
    let proposed = tool
        .get("result")
        .and_then(Value::as_str)
        .is_some_and(|r| r.starts_with(&crate::tools::files::proposal_result(&path)));
    (is_write && proposed && crate::tools::files::needs_approval(&path)).then_some(path)
}

fn proposal_tool<'a>(
    conversation: &'a mut Conversation,
    message_id: &str,
    tool_index: usize,
) -> anyhow::Result<(ProposalKind, &'a mut serde_yaml::Mapping)> {
    let message = conversation
        .messages
        .iter_mut()
        .find(|m| m.get("id").and_then(Value::as_str) == Some(message_id))
        .ok_or_else(|| anyhow::anyhow!("message {message_id} not found"))?;
    let tool = message
        .get_mut("toolUse")
        .and_then(Value::as_sequence_mut)
        .and_then(|tools| tools.get_mut(tool_index))
        .ok_or_else(|| anyhow::anyhow!("tool call {tool_index} not found"))?;
    let Some(kind) = proposal_kind(tool) else {
        anyhow::bail!("tool call {tool_index} is not a proposal");
    };
    let tool = tool
        .as_mapping_mut()
        .ok_or_else(|| anyhow::anyhow!("malformed tool call"))?;
    Ok((kind, tool))
}

/// Read a proposal from the conversation file. What gets written or started
/// always comes from here, never from the client, so only what the user was
/// shown can be acted on.
pub async fn read_proposal(
    vault: &Vault,
    conversation_id: &str,
    message_id: &str,
    tool_index: usize,
) -> anyhow::Result<Proposal> {
    let path = find_conversation_file(vault, conversation_id).await?;
    let mut conversation: Conversation = serde_yaml::from_str(&fs::read_to_string(&path).await?)?;
    let (kind, tool) = proposal_tool(&mut conversation, message_id, tool_index)?;
    let decision = tool
        .get(Value::String("proposal".into()))
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(Proposal { kind, decision })
}

/// Record the user's decision (`accepted` or `rejected`) on a proposal.
pub async fn record_proposal_decision(
    vault: &Vault,
    conversation_id: &str,
    message_id: &str,
    tool_index: usize,
    decision: &str,
) -> anyhow::Result<()> {
    let _lock = lock_conversation(vault, conversation_id).await;
    let path = find_conversation_file(vault, conversation_id).await?;
    let mut conversation: Conversation = serde_yaml::from_str(&fs::read_to_string(&path).await?)?;
    proposal_tool(&mut conversation, message_id, tool_index)?.1.insert(
        Value::String("proposal".into()),
        Value::String(decision.to_string()),
    );
    write_atomic(&path, &serde_yaml::to_string(&conversation)?).await?;
    Ok(())
}

/// A background thread's conversation, as first written: its brief as the
/// only message, marked running on this host.
pub struct NewThread<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub model: &'a str,
    pub parent_id: &'a str,
    pub host: &'a str,
    pub private: bool,
    pub message_id: &'a str,
    pub content: &'a str,
    pub workspace: Option<&'a crate::workspace::WorkspaceHeader>,
    /// The level its first turn runs at, kept for its later turns.
    pub effort: Option<&'a str>,
}

/// Create a thread's conversation file. Returns its path.
pub async fn create_thread_conversation(vault: &Vault, t: NewThread<'_>) -> anyhow::Result<PathBuf> {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut message = serde_yaml::Mapping::new();
    message.insert("id".into(), t.message_id.into());
    message.insert("role".into(), "user".into());
    message.insert("timestamp".into(), now.clone().into());
    message.insert("content".into(), t.content.into());
    let conversation = Conversation {
        id: t.id.to_string(),
        title: Some(t.title.to_string()),
        model: t.model.to_string(),
        created: now.clone(),
        updated: now,
        private: t.private.then_some(true),
        parent_id: Some(t.parent_id.to_string()),
        thread_status: Some("running".into()),
        thread_host: Some(t.host.to_string()),
        workspace: t.workspace.map(serde_yaml::to_value).transpose()?,
        effort: t.effort.map(str::to_string),
        messages: vec![Value::Mapping(message)],
        extra: Default::default(),
    };
    let path = vault
        .resolve("conversations")?
        .join(generate_filename(t.id, Some(t.title)));
    write_atomic(&path, &serde_yaml::to_string(&conversation)?).await?;
    Ok(path)
}

/// How many of a conversation's messages are the user's.
pub async fn user_message_count(vault: &Vault, conversation_id: &str) -> anyhow::Result<usize> {
    let path = find_conversation_file(vault, conversation_id).await?;
    let conversation: Conversation = serde_yaml::from_str(&fs::read_to_string(&path).await?)?;
    Ok(conversation.messages.iter().filter(|m| m.get("role").and_then(Value::as_str) == Some("user")).count())
}

/// A chat turning into the VM thread its first reply started.
pub struct Recast<'a> {
    pub model: &'a str,
    pub host: &'a str,
    pub private: bool,
    pub workspace: &'a crate::workspace::WorkspaceHeader,
    pub effort: Option<&'a str>,
    /// Shown, never sent to a model: says what happened.
    pub notice: &'a str,
    /// The brief, the agent's first message.
    pub message_id: &'a str,
    pub brief: &'a str,
}

/// Make a chat the VM thread its first reply asked for: it runs as a VM
/// thread from here on, with the brief after what was said so far.
pub async fn recast_into_vm_thread(vault: &Vault, conversation_id: &str, r: Recast<'_>) -> anyhow::Result<()> {
    let _lock = lock_conversation(vault, conversation_id).await;
    let path = find_conversation_file(vault, conversation_id).await?;
    let mut conversation: Conversation = serde_yaml::from_str(&fs::read_to_string(&path).await?)?;
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let message = |id: String, role: &str, content: &str| {
        let mut m = serde_yaml::Mapping::new();
        m.insert("id".into(), id.into());
        m.insert("role".into(), role.into());
        m.insert("timestamp".into(), now.clone().into());
        m.insert("content".into(), content.into());
        Value::Mapping(m)
    };
    conversation.messages.push(message(crate::threads::new_message_id(), "log", r.notice));
    conversation.messages.push(message(r.message_id.to_string(), "user", r.brief));
    conversation.model = r.model.to_string();
    conversation.thread_status = Some("running".into());
    conversation.thread_host = Some(r.host.to_string());
    conversation.workspace = Some(serde_yaml::to_value(r.workspace)?);
    if let Some(effort) = r.effort {
        conversation.effort = Some(effort.to_string());
    }
    if r.private {
        conversation.private = Some(true);
    }
    conversation.updated = now;
    write_atomic(&path, &serde_yaml::to_string(&conversation)?).await?;
    Ok(())
}

/// Record a thread's status: `running`, `done` or `failed`.
pub async fn set_thread_status(vault: &Vault, conversation_id: &str, status: &str) -> anyhow::Result<()> {
    let _lock = lock_conversation(vault, conversation_id).await;
    let path = find_conversation_file(vault, conversation_id).await?;
    let mut conversation: Conversation = serde_yaml::from_str(&fs::read_to_string(&path).await?)?;
    conversation.thread_status = Some(status.to_string());
    write_atomic(&path, &serde_yaml::to_string(&conversation)?).await?;
    Ok(())
}

/// Append a message no model turn produced: a thread's outcome posted in the
/// conversation that started it (`assistant`, so later turns there see it), or
/// a line recording why a thread stopped (`log`, shown but never sent to a
/// model). Writing it starts no turn.
pub async fn append_notice(
    vault: &Vault,
    conversation_id: &str,
    role: &str,
    content: &str,
    contains_private: bool,
) -> anyhow::Result<()> {
    let _lock = lock_conversation(vault, conversation_id).await;
    let path = find_conversation_file(vault, conversation_id).await?;
    let mut conversation: Conversation = serde_yaml::from_str(&fs::read_to_string(&path).await?)?;
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut message = serde_yaml::Mapping::new();
    message.insert("id".into(), crate::threads::new_message_id().into());
    message.insert("role".into(), role.into());
    message.insert("timestamp".into(), now.clone().into());
    message.insert("content".into(), content.into());
    conversation.messages.push(Value::Mapping(message));
    conversation.updated = now;
    if contains_private {
        conversation.private = Some(true);
    }
    write_atomic(&path, &serde_yaml::to_string(&conversation)?).await?;
    Ok(())
}

pub(crate) async fn find_conversation_file(vault: &Vault, conversation_id: &str) -> anyhow::Result<PathBuf> {
    let dir = vault.resolve("conversations")?;
    let mut entries = fs::read_dir(&dir).await?;
    let exact = format!("{}.yaml", conversation_id);
    let prefix = format!("{}-", conversation_id);
    while let Some(entry) = entries.next_entry().await? {
        let name_os = entry.file_name();
        let name = name_os.to_string_lossy();
        if !name.ends_with(".yaml") {
            continue;
        }
        if name == exact || name.starts_with(&prefix) {
            return Ok(entry.path());
        }
    }
    anyhow::bail!(
        "conversation file not found for id {} (looked in {})",
        conversation_id,
        dir.display()
    )
}

fn generate_filename(id: &str, title: Option<&str>) -> String {
    match title {
        Some(t) => {
            let slug = generate_slug(t);
            if slug.is_empty() {
                format!("{}.yaml", id)
            } else {
                format!("{}-{}.yaml", id, slug)
            }
        }
        None => format!("{}.yaml", id),
    }
}

fn generate_slug(title: &str) -> String {
    let lower = title.to_lowercase();
    let mut slug = String::new();
    let mut last_dash = true;
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-');
    trimmed.chars().take(50).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn proposals_are_found_and_decided_on_the_tool_call() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("conversations")).unwrap();
        std::fs::write(
            dir.path().join("conversations/c1-remember.yaml"),
            "id: c1\nmodel: claude/opus\ncreated: x\nupdated: x\nmessages:\n\
             - id: m1\n  role: assistant\n  content: ok\n  toolUse:\n\
             \x20 - type: mcp__alloy__read_file\n    input:\n      path: memory.md\n\
             \x20 - type: mcp__alloy__write_file\n    input:\n      path: memory.md\n      content: \"# Memory\\n- likes tea\\n\"\n    result: \"Proposed a change to memory.md. It has NOT been saved.\"\n\
             \x20 - type: write_file\n    input:\n      path: memory.md\n      content: old\n    result: Successfully wrote to memory.md\n\
             \x20 - type: mcp__alloy__write_file\n    input:\n      path: skills/flux/SKILL.md\n      content: new steps\n    result: \"Proposed a change to skills/flux/SKILL.md. It has NOT been saved.\"\n\
             \x20 - type: write_file\n    input:\n      path: notes/x.md\n      content: x\n    result: \"Proposed a change to notes/x.md.\"\n",
        )
        .unwrap();
        let vault = Vault::new(dir.path().to_path_buf()).unwrap();

        let p = read_proposal(&vault, "c1", "m1", 1).await.unwrap();
        assert_eq!(
            p.kind,
            ProposalKind::File { path: "memory.md".into(), content: "# Memory\n- likes tea\n".into() }
        );
        assert!(p.decision.is_none());

        // Only a write to memory.md is a proposal, and only one made as a
        // proposal: a direct write from before proposals existed is not.
        assert!(read_proposal(&vault, "c1", "m1", 0).await.is_err());
        assert!(read_proposal(&vault, "c1", "m1", 2).await.is_err());
        assert!(read_proposal(&vault, "c1", "nope", 1).await.is_err());

        record_proposal_decision(&vault, "c1", "m1", 1, "accepted").await.unwrap();
        let p = read_proposal(&vault, "c1", "m1", 1).await.unwrap();
        assert_eq!(p.decision.as_deref(), Some("accepted"));

        // A skill change is a proposal the same way and carries its path;
        // a note write is never one, whatever its result says.
        let p = read_proposal(&vault, "c1", "m1", 3).await.unwrap();
        assert_eq!(
            p.kind,
            ProposalKind::File { path: "skills/flux/SKILL.md".into(), content: "new steps".into() }
        );
        assert!(read_proposal(&vault, "c1", "m1", 4).await.is_err());
    }

    #[tokio::test]
    async fn a_thread_proposal_is_the_brief_the_user_will_approve() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("conversations")).unwrap();
        std::fs::write(
            dir.path().join("conversations/c1.yaml"),
            "id: c1\nmodel: mlx/q\ncreated: x\nupdated: x\nmessages:\n\
             - id: m1\n  role: assistant\n  content: ok\n  toolUse:\n\
             \x20 - type: spawn_thread\n    input:\n      title: Research\n      brief: Look into X\n      model: cloud/fav\n      effort: high\n    result: \"Proposed a thread on cloud/fav. It has NOT been started.\"\n\
             \x20 - type: spawn_thread\n    input:\n      title: Local\n      brief: Y\n      model: mlx/q\n    result: Started thread [[conversations/x]] on mlx/q.\n\
             \x20 - type: spawn_thread\n    input:\n      title: \" Spaced \"\n      brief: Z\n      model: \"cloud/fav \"\n    result: \"Proposed a thread on cloud/fav. It has NOT been started.\"\n",
        )
        .unwrap();
        let vault = Vault::new(dir.path().to_path_buf()).unwrap();

        let p = read_proposal(&vault, "c1", "m1", 0).await.unwrap();
        assert_eq!(
            p.kind,
            ProposalKind::Thread {
                title: "Research".into(),
                brief: "Look into X".into(),
                model: "cloud/fav".into(),
                // Asked for by the model, so approving it keeps it.
                effort: Some("high".into()),
            }
        );
        // A thread that started straight away is not something to approve.
        assert!(read_proposal(&vault, "c1", "m1", 1).await.is_err());
        // spawn_thread trims the model it names in its result; so does the reader.
        assert_eq!(
            read_proposal(&vault, "c1", "m1", 2).await.unwrap().kind,
            ProposalKind::Thread { title: "Spaced".into(), brief: "Z".into(), model: "cloud/fav".into(), effort: None }
        );

        record_proposal_decision(&vault, "c1", "m1", 0, "accepted").await.unwrap();
        assert_eq!(read_proposal(&vault, "c1", "m1", 0).await.unwrap().decision.as_deref(), Some("accepted"));
    }

    #[test]
    fn slug_basics() {
        assert_eq!(generate_slug("Hello World"), "hello-world");
        assert_eq!(generate_slug("  Mixed!! Punct?  "), "mixed-punct");
        assert_eq!(
            generate_slug("Very long title that exceeds the fifty character limit imposed by the slug function"),
            "very-long-title-that-exceeds-the-fifty-character-l"
        );
    }

    #[test]
    fn filename_with_and_without_title() {
        assert_eq!(generate_filename("abc123", None), "abc123.yaml");
        assert_eq!(generate_filename("abc123", Some("Hello!")), "abc123-hello.yaml");
        // Title that slugs to empty should fall back to id-only.
        assert_eq!(generate_filename("abc123", Some("!!!")), "abc123.yaml");
    }

    /// The mark is what makes a conversation invisible to cloud models, so it
    /// has to survive the write that creates it — and every later write.
    #[tokio::test]
    async fn a_turn_that_read_private_material_marks_its_conversation_permanently() {
        let temp = tempfile::tempdir().unwrap();
        let conversations = temp.path().join("conversations");
        fs::create_dir_all(&conversations).await.unwrap();
        let path = conversations.join("conv-priv.yaml");
        fs::write(
            &path,
            "id: conv-priv\nmodel: mlx/test\ncreated: t\nupdated: t\nmessages: []\n",
        )
        .await
        .unwrap();
        let vault = Vault::new(temp.path().to_path_buf()).unwrap();

        let write = |content: &str, contains_private: bool| AssistantWrite {
            conversation_id: "conv-priv".into(),
            assistant_message_id: format!("m-{content}"),
            content: content.into(),
            error: None,
            failure_kind: None,
            partial_reasoning: None,
            incomplete_reason: None,
            usage: None,
            compacted: None,
            tool_use: Vec::new(),
            contains_private,
        };

        append_assistant_message(&vault, write("clean", false)).await.unwrap();
        let text = fs::read_to_string(&path).await.unwrap();
        assert!(!text.contains("private: true"), "unmarked turn marked it: {text}");

        append_assistant_message(&vault, write("touched", true)).await.unwrap();
        let text = fs::read_to_string(&path).await.unwrap();
        assert!(text.contains("private: true"), "{text}");
        // In the header, before messages, so the check stays a short read.
        let marker = text.find("private: true").unwrap();
        let messages = text.find("messages:").unwrap();
        assert!(marker < messages, "marker must precede messages: {text}");

        // Sticky: an ordinary turn afterwards must not un-mark a conversation
        // that already holds private material.
        append_assistant_message(&vault, write("later", false)).await.unwrap();
        let text = fs::read_to_string(&path).await.unwrap();
        assert!(text.contains("private: true"), "mark was cleared: {text}");
    }

    /// A thread's first run sets its status when it ends; a reply in it
    /// afterwards says how it stands now, so a thread that failed once and
    /// then answered isn't marked failed for good.
    #[tokio::test]
    async fn a_reply_in_a_thread_says_how_it_stands_now() {
        let temp = tempfile::tempdir().unwrap();
        let conversations = temp.path().join("conversations");
        fs::create_dir_all(&conversations).await.unwrap();
        let path = conversations.join("t.yaml");
        let vault = Vault::new(temp.path().to_path_buf()).unwrap();
        let status = |text: &str| serde_yaml::from_str::<serde_yaml::Value>(text).unwrap()["threadStatus"].as_str().map(str::to_string);
        let write = |error: Option<&str>| AssistantWrite {
            conversation_id: "t".into(),
            assistant_message_id: "m".into(),
            content: "c".into(),
            error: error.map(str::to_string),
            failure_kind: None,
            partial_reasoning: None,
            incomplete_reason: None,
            usage: None,
            compacted: None,
            tool_use: Vec::new(),
            contains_private: false,
        };
        let start = |thread_status: &str| {
            let header = if thread_status.is_empty() { String::new() } else { format!("threadStatus: {thread_status}\n") };
            format!("id: t\nmodel: m/x\ncreated: t\nupdated: t\n{header}messages: []\n")
        };

        fs::write(&path, start("failed")).await.unwrap();
        append_assistant_message(&vault, write(None)).await.unwrap();
        assert_eq!(status(&fs::read_to_string(&path).await.unwrap()).as_deref(), Some("done"));
        append_assistant_message(&vault, write(Some("boom"))).await.unwrap();
        assert_eq!(status(&fs::read_to_string(&path).await.unwrap()).as_deref(), Some("failed"));

        // The first run's own outcome is the thread runner's to record.
        fs::write(&path, start("running")).await.unwrap();
        append_assistant_message(&vault, write(Some("boom"))).await.unwrap();
        assert_eq!(status(&fs::read_to_string(&path).await.unwrap()).as_deref(), Some("running"));

        // An ordinary conversation gets no status.
        fs::write(&path, start("")).await.unwrap();
        append_assistant_message(&vault, write(Some("boom"))).await.unwrap();
        assert_eq!(status(&fs::read_to_string(&path).await.unwrap()), None);
    }

    #[tokio::test]
    async fn assistant_error_is_atomic_with_partial_content_and_tools() {
        let temp = tempfile::tempdir().unwrap();
        let conversations = temp.path().join("conversations");
        fs::create_dir_all(&conversations).await.unwrap();
        let path = conversations.join("conv-error.yaml");
        fs::write(
            &path,
            "id: conv-error\nmodel: mlx/test\ncreated: 2024-01-01T00:00:00Z\nupdated: 2024-01-01T00:00:00Z\nmessages: []\n",
        )
        .await
        .unwrap();
        let vault = Vault::new(temp.path().to_path_buf()).unwrap();

        append_assistant_message(
            &vault,
            AssistantWrite {
                conversation_id: "conv-error".into(),
                assistant_message_id: "assistant-error".into(),
                content: "Partial research.".into(),
                error: Some("model returned no final text".into()),
                failure_kind: None,
                partial_reasoning: None,
                incomplete_reason: None,
                usage: None,
                compacted: None,
                tool_use: vec![PersistedToolUse {
                    tool_type: "search_directory".into(),
                    input: Some(serde_json::json!({ "query": "cost basis" })),
                    result: Some("no result".into()),
                    is_error: None,
                }],
                contains_private: false,
            },
        )
        .await
        .unwrap();

        let saved: Conversation = serde_yaml::from_str(&fs::read_to_string(&path).await.unwrap())
            .unwrap();
        let message = saved.messages.last().unwrap().as_mapping().unwrap();
        assert_eq!(
            message
                .get(Value::String("error".into()))
                .and_then(Value::as_str),
            Some("model returned no final text")
        );
        assert!(message.contains_key(Value::String("toolUse".into())));
        assert_eq!(
            message
                .get(Value::String("content".into()))
                .and_then(Value::as_str),
            Some("Partial research.")
        );

        // Only the YAML: the temp file used for the atomic rename must not
        // survive the write, and no Markdown preview is written beside it.
        let mut entries = fs::read_dir(&conversations).await.unwrap();
        let mut names = Vec::new();
        while let Some(entry) = entries.next_entry().await.unwrap() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        assert_eq!(names, vec!["conv-error.yaml"]);
    }

    /// A turn cut short by its context budget is a real answer, so it is stored
    /// as content plus a marker — never as an error.
    #[tokio::test]
    async fn an_answer_cut_short_is_labelled_in_the_yaml() {
        let temp = tempfile::tempdir().unwrap();
        let conversations = temp.path().join("conversations");
        fs::create_dir_all(&conversations).await.unwrap();
        let path = conversations.join("conv-partial.yaml");
        fs::write(
            &path,
            "id: conv-partial\nmodel: mlx/test\ncreated: 2024-01-01T00:00:00Z\nupdated: 2024-01-01T00:00:00Z\nmessages: []\n",
        )
        .await
        .unwrap();
        let vault = Vault::new(temp.path().to_path_buf()).unwrap();

        append_assistant_message(
            &vault,
            AssistantWrite {
                conversation_id: "conv-partial".into(),
                assistant_message_id: "assistant-partial".into(),
                content: "Here is what I found.".into(),
                error: None,
                failure_kind: None,
                partial_reasoning: None,
                incomplete_reason: Some("context_budget".into()),
                usage: None,
                compacted: None,
                tool_use: vec![],
                contains_private: false,
            },
        )
        .await
        .unwrap();

        let saved: Conversation = serde_yaml::from_str(&fs::read_to_string(&path).await.unwrap())
            .unwrap();
        let message = saved.messages.last().unwrap().as_mapping().unwrap();
        assert_eq!(
            message
                .get(Value::String("incompleteReason".into()))
                .and_then(Value::as_str),
            Some("context_budget")
        );
        assert!(!message.contains_key(Value::String("error".into())));
    }
}

// Helper used by router setup so we don't import Path elsewhere.
#[allow(dead_code)]
fn ensure_dir_exists(p: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(p)
}
