//! Execute scheduled tasks with optional conditional delivery.

use chrono::Utc;
use regex::Regex;
use serde_yaml::Value;

use crate::execution_policy::ExecutionPolicy;
use crate::providers::WireMessage;
use crate::streaming::{run_to_completion, StartParams, TurnFailed};
use crate::tasks::model::{ScheduledTask, TaskRunOutcome, TaskVerdict};
use crate::AppState;

const MAX_BASELINE_CHARS: usize = 14_000;

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn unconditional_system_prompt() -> String {
    format!(
        "You are executing a scheduled task for the user.\n\n\
         Current time: {} UTC\n\n\
         Complete the task and return the useful result directly. You have access to tools; use them as needed. \
         This is an unattended scheduled run, so be concise, specific, and do not ask follow-up questions.",
        Utc::now().format("%Y-%m-%d %H:%M")
    )
}

fn conditional_system_prompt(condition: &str, has_baseline: bool) -> String {
    let baseline_guidance = if has_baseline {
        "The last delivered result is included in the conversation. Do not trigger again for substantially unchanged information. If the condition became false and is now true again, that is a new trigger."
    } else {
        "There is no previous delivered result. Evaluate the actual condition on this first run; do NOT trigger merely to establish a baseline."
    };
    format!(
        "You are executing a scheduled task with conditional delivery.\n\n\
         Current time: {} UTC\n\n\
         TRIGGER CONDITION:\n{}\n\n\
         Complete the task using tools as needed, then decide whether its result should be delivered.\n\
         {}\n\n\
         IF THE CONDITION IS MET and this is a useful new notification:\n\
         Write the user-facing result, then end with:\n```json\n{{\"triggered\": true}}\n```\n\n\
         IF THE CONDITION IS NOT MET or the result is a duplicate:\n\
         End with only a brief verdict block:\n```json\n{{\"triggered\": false, \"reason\": \"brief explanation\"}}\n```\n\n\
         You MUST end with one of those JSON blocks.",
        Utc::now().format("%Y-%m-%d %H:%M"),
        condition,
        baseline_guidance,
    )
}

fn extract_last_delivery(task: &ScheduledTask) -> Option<String> {
    let delivered_at = task.last_delivered_at.as_deref()?;
    task.messages.iter().find_map(|message| {
        let map = message.as_mapping()?;
        let role = map.get(Value::String("role".into()))?.as_str()?;
        let timestamp = map.get(Value::String("timestamp".into()))?.as_str()?;
        if role == "assistant" && timestamp == delivered_at {
            map.get(Value::String("content".into()))?
                .as_str()
                .map(str::to_string)
        } else {
            None
        }
    })
}

pub async fn run(task: &ScheduledTask, state: &AppState) -> TaskRunOutcome {
    let mut messages = Vec::new();
    let baseline = task
        .trigger
        .as_ref()
        .and_then(|_| extract_last_delivery(task));
    if let Some(value) = baseline.as_deref() {
        let truncated = truncate_chars(value, MAX_BASELINE_CHARS);
        messages.push(WireMessage {
            id: None,
            role: "user".into(),
            content: format!("LAST DELIVERED RESULT:\n\n{}", truncated),
            attachments: Vec::new(),
            sent_at: None,
        });
        messages.push(WireMessage {
            id: None,
            role: "assistant".into(),
            content: "I will use this only to avoid duplicate notifications and will evaluate the current condition independently.".into(),
            attachments: Vec::new(),
            sent_at: None,
        });
    }
    messages.push(WireMessage {
        id: None,
        role: "user".into(),
        content: task.prompt.clone(),
        attachments: Vec::new(),
        sent_at: None,
    });

    let system_prompt = match task.trigger.as_ref() {
        Some(trigger) => conditional_system_prompt(&trigger.condition, baseline.is_some()),
        None => unconditional_system_prompt(),
    };
    let session_id = format!("task-{}-{}", task.id, Utc::now().timestamp_millis());
    let live = state.live.snapshot();
    let execution_policy = resolve_policy(&live.config, task);
    tracing::info!(
        task_id = %task.id,
        max_iterations = execution_policy.max_iterations,
        max_web_searches = execution_policy.max_web_searches,
        max_output_tokens = execution_policy.max_output_tokens,
        "task execution policy resolved"
    );
    let params = StartParams {
        session_id,
        conversation_id: task.id.clone(),
        assistant_message_id: None,
        model: task.model.clone(),
        effort: task.effort.clone(),
        messages,
        system_prompt: Some(system_prompt),
        is_first_message: false,
        user_message_content: task.prompt.clone(),
        invoke_skill: None,
        skip_persist: true,
        retry_connect: true,
        execution_policy,
        // Threads are chat-only.
        threads: None,
        cloud_trust_only: false,
    };

    // Pass the server's own URL so tool-capable providers that reach back in
    // over HTTP (the Claude Code CLI via the MCP bridge) can use Alloy's tools
    // — otherwise a `claude-cli/*` task runs text-only and can't web search.
    let self_base_url = state.self_base_url.read().ok().and_then(|u| u.clone());

    match run_to_completion(
        &state.sessions,
        live.providers.clone(),
        state.vault.clone(),
        live.tools.clone(),
        state.model_cache.clone(),
        live.config.compaction,
        self_base_url,
        params,
    )
    .await
    {
        Ok(session_outcome) => {
            let usage = session_outcome
                .usage
                .as_ref()
                .and_then(|value| serde_yaml::to_value(value).ok());
            if task.trigger.is_some() {
                parse_conditional_response(&session_outcome.content, usage)
            } else {
                TaskRunOutcome {
                    result: TaskVerdict::Completed,
                    response: session_outcome.content.trim().to_string(),
                    error: None,
                    usage,
                    failure_kind: None,
                    partial_reasoning: None,
                }
            }
        }
        Err(error) => {
            let failed = error.downcast_ref::<TurnFailed>();
            TaskRunOutcome {
                result: TaskVerdict::Error,
                response: String::new(),
                failure_kind: failed.and_then(|turn| turn.failure_kind).map(str::to_owned),
                partial_reasoning: failed.and_then(|turn| turn.partial_reasoning.clone()),
                error: Some(error.to_string()),
                usage: None,
            }
        }
    }
}

/// Resolve the limits for one task run. Deliberately a pure function of the
/// config and the task: cron and **Run now** both reach it through
/// `scheduler::run_once` -> `executor::run`, and nothing about *why* the run
/// started is an input, so the two entry points cannot diverge.
fn resolve_policy(config: &crate::config::Config, task: &ScheduledTask) -> ExecutionPolicy {
    ExecutionPolicy::task(
        &config.task_execution,
        task.execution.as_ref(),
        crate::local::model_is_local(config, &task.model),
    )
}

pub fn parse_conditional_response(content: &str, usage: Option<Value>) -> TaskRunOutcome {
    let block_re = Regex::new(r"(?s)```(?:json)?\s*(\{.*?\})\s*```\s*$").unwrap();
    let bare_re = Regex::new(r#"(?s)\{[^{}]*"triggered"[^{}]*\}\s*$"#).unwrap();

    let (json, strip_re) = if let Some(captures) = block_re.captures(content) {
        (
            captures.get(1).unwrap().as_str().to_string(),
            block_re.clone(),
        )
    } else if let Some(found) = bare_re.find(content) {
        (found.as_str().to_string(), bare_re.clone())
    } else {
        return TaskRunOutcome {
            result: TaskVerdict::Error,
            response: truncate_chars(content.trim(), 4_000),
            error: Some("Model response did not end with the required JSON verdict.".into()),
            usage,
            failure_kind: None,
            partial_reasoning: None,
        };
    };

    let parsed: serde_json::Value = match serde_json::from_str(&json) {
        Ok(value) => value,
        Err(error) => {
            return TaskRunOutcome {
                result: TaskVerdict::Error,
                response: truncate_chars(content.trim(), 4_000),
                error: Some(format!("Model returned an invalid JSON verdict: {}", error)),
                usage,
                failure_kind: None,
                partial_reasoning: None,
            };
        }
    };
    let triggered = match parsed.get("triggered").and_then(|value| value.as_bool()) {
        Some(value) => value,
        None => {
            return TaskRunOutcome {
                result: TaskVerdict::Error,
                response: truncate_chars(content.trim(), 4_000),
                error: Some("Model verdict field `triggered` must be true or false.".into()),
                usage,
                failure_kind: None,
                partial_reasoning: None,
            };
        }
    };

    if triggered {
        let response = strip_re.replace(content, "").trim().to_string();
        TaskRunOutcome {
            result: TaskVerdict::Triggered,
            response: if response.is_empty() {
                "Condition met.".into()
            } else {
                response
            },
            error: None,
            usage,
            failure_kind: None,
            partial_reasoning: None,
        }
    } else {
        TaskRunOutcome {
            result: TaskVerdict::Skipped,
            response: parsed
                .get("reason")
                .and_then(|value| value.as_str())
                .unwrap_or("Condition not met")
                .to_string(),
            error: None,
            usage,
            failure_kind: None,
            partial_reasoning: None,
        }
    }
}

pub fn apply_outcome(task: &mut ScheduledTask, outcome: &TaskRunOutcome, runner: &str) -> String {
    use crate::tasks::model::{push_delivery_messages, push_history, TaskAttempt};

    // `updated` is the task's last *edit* time and drives timeline ordering,
    // so a run deliberately leaves it alone: run activity lives in
    // `last_run_at` / `last_delivered_at` / `history`.
    let now = now_iso();
    task.last_run_at = Some(now.clone());
    task.running = None;

    match outcome.result {
        TaskVerdict::Completed | TaskVerdict::Triggered => {
            push_delivery_messages(task, &outcome.response, outcome.usage.as_ref(), &now);
            task.last_delivered_at = Some(now.clone());
            push_history(
                task,
                TaskAttempt {
                    timestamp: now.clone(),
                    result: outcome.result,
                    reasoning: outcome.response.chars().take(200).collect(),
                    runner: Some(runner.to_string()),
                    error: None,
                    usage: outcome.usage.clone(),
                    failure_kind: None,
                    partial_reasoning: None,
                },
            );
        }
        TaskVerdict::Skipped => push_history(
            task,
            TaskAttempt {
                timestamp: now.clone(),
                result: TaskVerdict::Skipped,
                reasoning: outcome.response.clone(),
                runner: Some(runner.to_string()),
                error: None,
                usage: outcome.usage.clone(),
                failure_kind: None,
                partial_reasoning: None,
            },
        ),
        TaskVerdict::Error => push_history(
            task,
            TaskAttempt {
                timestamp: now.clone(),
                result: TaskVerdict::Error,
                reasoning: String::new(),
                runner: Some(runner.to_string()),
                error: outcome.error.clone(),
                usage: outcome.usage.clone(),
                failure_kind: outcome.failure_kind.clone(),
                partial_reasoning: outcome.partial_reasoning.clone(),
            },
        ),
    }
    now
}

fn truncate_chars(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        value.to_string()
    } else {
        format!(
            "{}\n…[truncated]",
            value.chars().take(max).collect::<String>()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::model::{TaskSchedule, TaskTrigger, TaskVerdict};
    use serde_yaml::Mapping;

    fn task(conditional: bool) -> ScheduledTask {
        ScheduledTask {
            id: "task".into(),
            created: "2026-07-20T00:00:00Z".into(),
            updated: "2026-07-20T00:00:00Z".into(),
            title: "Task".into(),
            model: "mlx/test".into(),
            effort: None,
            enabled: true,
            email: false,
            prompt: "Do it".into(),
            schedule: TaskSchedule {
                cron: "0 8 * * *".into(),
                timezone: "UTC".into(),
            },
            trigger: conditional.then(|| TaskTrigger {
                condition: "When relevant".into(),
            }),
            execution: None,
            last_scheduled_at: None,
            last_run_at: None,
            last_delivered_at: None,
            history: None,
            running: None,
            messages: vec![],
            extra: Mapping::new(),
        }
    }

    #[test]
    fn task_runs_get_generous_limits_that_config_and_task_can_override() {
        use crate::execution_policy::ExecutionOverrides;

        let mut config = crate::config::Config::default();
        let mut value = task(false);

        // Defaults: well above the interactive limits, so an unattended run can
        // keep working where a chat turn would be cut short.
        let interactive = ExecutionPolicy::interactive();
        let defaults = resolve_policy(&config, &value);
        assert!(defaults.is_task);
        assert!(defaults.max_iterations > interactive.max_iterations);
        assert!(defaults.max_web_searches > interactive.max_web_searches);
        assert!(defaults.max_output_tokens > interactive.max_output_tokens);

        config.task_execution = ExecutionOverrides {
            max_iterations: Some(35),
            ..Default::default()
        };
        assert_eq!(resolve_policy(&config, &value).max_iterations, 35);

        value.execution = Some(ExecutionOverrides {
            max_iterations: Some(60),
            max_web_searches: Some(20),
            ..Default::default()
        });
        let resolved = resolve_policy(&config, &value);
        assert_eq!(resolved.max_iterations, 60, "per-task wins over global");
        assert_eq!(resolved.max_web_searches, 20);

        // An interactive conversation is untouched by either override.
        assert_eq!(ExecutionPolicy::interactive(), interactive);
    }

    /// A local thinking model can spend 16k tokens thinking before it writes a
    /// word, so a task on one gets the local reply budget chat already has.
    #[test]
    fn tasks_on_a_local_model_get_the_local_output_budget() {
        use crate::config::{ProviderConfig, ProviderKind};
        use crate::execution_policy::{LOCAL_MAX_OUTPUT_TOKENS, TASK_MAX_OUTPUT_TOKENS};

        let provider = |id: &str, base_url: &str, local| ProviderConfig {
            id: id.into(),
            kind: ProviderKind::OpenaiCompatible,
            adapter: None,
            base_url: Some(base_url.into()),
            api_key: String::new(),
            command: None,
            oauth_token: None,
            local,
        };
        let config = crate::config::Config {
            providers: vec![
                provider("mlx", "http://omlx.lan:8000/v1", Some(true)),
                provider("cloud", "https://example.com/v1", None),
            ],
            ..crate::config::Config::default()
        };
        let mut value = task(false);

        value.model = "mlx/test".into();
        assert_eq!(resolve_policy(&config, &value).max_output_tokens, LOCAL_MAX_OUTPUT_TOKENS);

        value.model = "cloud/test".into();
        assert_eq!(resolve_policy(&config, &value).max_output_tokens, TASK_MAX_OUTPUT_TOKENS);
    }

    /// Manual **Run now** and cron share `run_once`, so the only inputs to the
    /// policy are the config and the task itself.
    #[test]
    fn manual_and_scheduled_runs_resolve_the_same_policy() {
        let config = crate::config::Config::default();
        let value = task(true);
        assert_eq!(resolve_policy(&config, &value), resolve_policy(&config, &value));
    }

    #[test]
    fn parses_triggered_response() {
        let outcome = parse_conditional_response(
            "Bitcoin crossed the threshold.\n```json\n{\"triggered\": true}\n```",
            None,
        );
        assert_eq!(outcome.result, TaskVerdict::Triggered);
        assert_eq!(outcome.response, "Bitcoin crossed the threshold.");
    }

    #[test]
    fn parses_skipped_response() {
        let outcome = parse_conditional_response(
            "```json\n{\"triggered\": false, \"reason\": \"still above threshold\"}\n```",
            None,
        );
        assert_eq!(outcome.result, TaskVerdict::Skipped);
        assert_eq!(outcome.response, "still above threshold");
    }

    #[test]
    fn missing_or_invalid_verdict_is_error_with_copyable_response() {
        let missing = parse_conditional_response("plain response asking a question", None);
        assert_eq!(missing.result, TaskVerdict::Error);
        assert_eq!(
            missing.error.as_deref(),
            Some("Model response did not end with the required JSON verdict.")
        );
        assert_eq!(missing.response, "plain response asking a question");

        let invalid = parse_conditional_response("{\"triggered\": \"yes\"}", None);
        assert_eq!(invalid.result, TaskVerdict::Error);
        assert_eq!(
            invalid.error.as_deref(),
            Some("Model verdict field `triggered` must be true or false.")
        );
        assert_eq!(invalid.response, "{\"triggered\": \"yes\"}");
    }

    #[test]
    fn unconditional_text_does_not_need_verdict() {
        let outcome = TaskRunOutcome {
            result: TaskVerdict::Completed,
            response: "Daily report".into(),
            error: None,
            usage: None,
            failure_kind: None,
            partial_reasoning: None,
        };
        assert_eq!(outcome.result, TaskVerdict::Completed);
    }

    #[test]
    fn completed_and_triggered_outcomes_are_delivered() {
        for verdict in [TaskVerdict::Completed, TaskVerdict::Triggered] {
            let mut value = task(verdict == TaskVerdict::Triggered);
            apply_outcome(
                &mut value,
                &TaskRunOutcome {
                    result: verdict,
                    response: "Useful result".into(),
                    error: None,
                    usage: None,
                    failure_kind: None,
                    partial_reasoning: None,
                },
                "legomenon",
            );
            assert!(value.last_delivered_at.is_some());
            assert_eq!(value.messages.len(), 2);
            assert_eq!(value.history.as_ref().unwrap()[0].result, verdict);
            assert_eq!(
                value.history.as_ref().unwrap()[0].runner.as_deref(),
                Some("legomenon")
            );
        }
    }

    #[test]
    fn failed_outcome_keeps_reasoning_on_the_newest_attempt_only() {
        let failed = |thinking: &str| TaskRunOutcome {
            result: TaskVerdict::Error,
            response: String::new(),
            error: Some("model used tools but returned no final text".into()),
            usage: None,
            failure_kind: None,
            partial_reasoning: Some(thinking.into()),
        };
        let mut value = task(false);
        apply_outcome(&mut value, &failed("first run thinking"), "smusmini");
        apply_outcome(&mut value, &failed("second run thinking"), "smusmini");

        let history = value.history.as_ref().unwrap();
        assert_eq!(
            history[0].partial_reasoning.as_deref(),
            Some("second run thinking")
        );
        assert_eq!(history[1].partial_reasoning, None);
        let yaml = serde_yaml::to_string(&value).unwrap();
        assert!(yaml.contains("partialReasoning: second run thinking"), "{yaml}");
    }

    #[test]
    fn skipped_outcome_records_history_without_delivery() {
        let mut value = task(true);
        apply_outcome(
            &mut value,
            &TaskRunOutcome {
                result: TaskVerdict::Skipped,
                response: "Condition not met".into(),
                error: None,
                usage: None,
                failure_kind: None,
                partial_reasoning: None,
            },
            "smusmini",
        );
        assert!(value.last_delivered_at.is_none());
        assert!(value.messages.is_empty());
        assert_eq!(
            value.history.as_ref().unwrap()[0].result,
            TaskVerdict::Skipped
        );
    }
}
