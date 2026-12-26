//! Manual scheduled-task execution routes.

use axum::{
    extract::{Path, State},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};

use crate::tasks::model::{TaskRunOutcome, TaskVerdict};
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/tasks", get(list_handler))
        .route("/api/tasks/{id}/run", post(run_handler))
}

/// `GET /api/tasks`: every task file, as `/api/startup` gives them, so a
/// resync reads the task list in one request rather than one per file.
async fn list_handler(State(state): State<AppState>) -> Json<serde_json::Value> {
    let tasks = read_task_summaries(&state.vault.root().join("tasks")).await.unwrap_or_default();
    Json(serde_json::Value::Object(tasks))
}

/// The task files for the task list, each with only its newest delivered
/// result. A task keeps every result it delivers, so its file grows with each
/// run: 19 tasks came to 2 MB, 1.8 MB of it old results that only the task's
/// own page shows. That page loads the whole file.
pub(crate) async fn read_task_summaries(
    dir: &std::path::Path,
) -> std::io::Result<serde_json::Map<String, serde_json::Value>> {
    let mut files = crate::routes::fs::read_headers(dir, ".yaml", None).await?;
    for file in files.values_mut() {
        if let Some(content) = file.get_mut("content") {
            if let Some(trimmed) = content.as_str().and_then(trim_task_messages) {
                *content = serde_json::Value::String(trimmed);
            }
        }
    }
    Ok(files)
}

/// `yaml` with its top-level `messages` cut down to the newest assistant
/// message, and `messagesTrimmed: true` added, or `None` to leave it alone:
/// nothing to cut, or a layout this doesn't recognize. Only the `messages`
/// list changes; every other line is kept as it was.
pub(crate) fn trim_task_messages(yaml: &str) -> Option<String> {
    let lines: Vec<&str> = yaml.split_inclusive('\n').collect();
    let start = lines.iter().position(|l| l.trim_end() == "messages:")?;
    let end = lines[start + 1..]
        .iter()
        .position(|l| l.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_'))
        .map_or(lines.len(), |i| start + 1 + i);
    // The list's items, each from its `- ` line to the next.
    let mut items: Vec<std::ops::Range<usize>> = Vec::new();
    for i in start + 1..end {
        if lines[i].starts_with("- ") {
            items.push(i..i + 1);
        } else if let Some(item) = items.last_mut() {
            item.end = i + 1;
        } else if !lines[i].trim().is_empty() {
            return None;
        }
    }
    let is_assistant = |item: &std::ops::Range<usize>| {
        lines[item.clone()].iter().any(|l| matches!(l.trim_end(), "- role: assistant" | "  role: assistant"))
    };
    let newest = items.iter().rev().find(|item| is_assistant(item))?;
    if items.len() == 1 {
        return None;
    }
    let mut out = String::with_capacity(yaml.len());
    out.extend(lines[..=start].iter().copied());
    out.extend(lines[newest.clone()].iter().copied());
    out.extend(lines[end..].iter().copied());
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("messagesTrimmed: true\n");
    // Only hand back what still reads as the same task, one message shorter.
    let parsed: serde_yaml::Value = serde_yaml::from_str(&out).ok()?;
    let kept = parsed.get("messages")?.as_sequence()?.len();
    (kept == 1).then_some(out)
}

async fn run_handler(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match crate::tasks::scheduler::run_by_id(&state, &state.tasks.inflight, &id).await {
        Ok(outcome) => Json(outcome).into_response(),
        Err(error) => {
            tracing::warn!("task run {} failed: {}", id, error);
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                Json(TaskRunOutcome {
                    result: TaskVerdict::Error,
                    response: String::new(),
                    error: Some(error.to_string()),
                    usage: None,
                    failure_kind: None,
                    partial_reasoning: None,
                }),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::trim_task_messages;

    const TASK: &str = "id: t1\ntitle: Briefing\nprompt: |-\n  Say hi.\n  - not a message\nschedule:\n  cron: 0 6 * * *\nhistory:\n- result: completed\n  runner: mini\nmessages:\n- role: user\n  timestamp: 2026-10-24T13:02:03.449Z\n  content: run\n- role: assistant\n  timestamp: 2026-10-24T13:03:00.000Z\n  content: |-\n    old result\n    - with a dash line\n- role: user\n  content: run\n- content: |-\n    newest result\n  role: assistant\n  timestamp: 2026-12-25T14:01:43.691Z\n- role: user\n  content: a run still going\nlastRunAt: 2026-12-25T14:01:43.691Z\n";

    #[test]
    fn the_task_list_gets_only_the_newest_result() {
        let out = trim_task_messages(TASK).expect("trimmed");
        let task: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        let messages = task["messages"].as_sequence().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["content"].as_str(), Some("newest result"));
        assert_eq!(task["messagesTrimmed"].as_bool(), Some(true));
        // Everything else reads as before.
        let full: serde_yaml::Value = serde_yaml::from_str(TASK).unwrap();
        for key in ["id", "title", "prompt", "schedule", "history", "lastRunAt"] {
            assert_eq!(task[key], full[key], "{key}");
        }
        assert!(!out.contains("old result"), "{out}");
    }

    #[test]
    fn a_task_with_nothing_to_cut_is_left_alone() {
        assert_eq!(trim_task_messages("id: t\nmessages: []\n"), None);
        assert_eq!(trim_task_messages("id: t\nmessages:\n- role: assistant\n  content: only\n"), None);
        assert_eq!(trim_task_messages("id: t\nmessages:\n- role: user\n  content: q\n"), None);
        assert_eq!(trim_task_messages("id: t\n"), None);
    }
}
