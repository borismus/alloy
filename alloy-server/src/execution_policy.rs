//! Internal limits for interactive and unattended model turns.
//!
//! A scheduled task values completeness over latency, while an interactive turn
//! must remain responsive. The policy is attached to `StartParams` with
//! `#[serde(skip)]`, so an HTTP caller cannot opt an ordinary chat into the more
//! expensive task limits. Task values may be overridden globally in
//! `config.yaml` and then per task; every value is clamped to a hard ceiling so
//! configuration can be generous without becoming unbounded.

use serde::{Deserialize, Serialize};

/// Raised from 10: vault research ("synthesize my values from everything I've
/// written") legitimately needs dozens of reads, and two such local-model
/// chats were cut off mid-research. The per-turn context budget now prevents
/// overflowing the model's window, so this only guards runaway loops and cost.
pub const INTERACTIVE_MAX_ITERATIONS: u32 = 20;
pub const INTERACTIVE_MAX_WEB_SEARCHES: u32 = 3;
pub const INTERACTIVE_MAX_OUTPUT_TOKENS: u32 = 8_192;
/// Local models get the largest reply budget, in chat and in tasks. Their
/// tokens cost nothing, and a reasoning model's hidden thinking counts against
/// the same cap: a Qwen synthesis stopped mid-sentence at 8,192 after spending
/// ~6k on thinking, and a Qwen weekly-review task spent all 16,384 of a
/// tool-free wrap-up on thinking and returned no text. The per-turn context
/// budget reserves this, so it can't overflow.
pub const LOCAL_MAX_OUTPUT_TOKENS: u32 = HARD_MAX_OUTPUT_TOKENS;
/// Claude Code owns its agent loop; interactive Alloy gives it 20 turns, the
/// same budget as Alloy's own loop.
pub const INTERACTIVE_CLI_AGENT_TURNS: u32 = 20;

pub const TASK_MAX_ITERATIONS: u32 = 30;
pub const TASK_MAX_WEB_SEARCHES: u32 = 10;
pub const TASK_MAX_OUTPUT_TOKENS: u32 = 16_384;

const HARD_MAX_ITERATIONS: u32 = 100;
const HARD_MAX_WEB_SEARCHES: u32 = 50;
const HARD_MAX_OUTPUT_TOKENS: u32 = 32_768;
const MIN_OUTPUT_TOKENS: u32 = 1_024;

/// Optional values accepted both under top-level `taskExecution:` and an
/// individual task's `execution:` block. Per-task values take precedence.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iterations: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_web_searches: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
}

impl ExecutionOverrides {
    pub fn is_empty(&self) -> bool {
        self.max_iterations.is_none()
            && self.max_web_searches.is_none()
            && self.max_output_tokens.is_none()
    }
}

/// Fully resolved limits carried by one model turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionPolicy {
    pub max_iterations: u32,
    pub max_web_searches: u32,
    pub max_output_tokens: u32,
    /// Provider-owned loops (currently Claude Code) need a separate resolved
    /// value so the interactive path can retain its historical 20-turn limit.
    pub cli_agent_turns: u32,
    pub is_task: bool,
}

impl Default for ExecutionPolicy {
    fn default() -> Self {
        Self::interactive()
    }
}

impl ExecutionPolicy {
    pub const fn interactive() -> Self {
        Self {
            max_iterations: INTERACTIVE_MAX_ITERATIONS,
            max_web_searches: INTERACTIVE_MAX_WEB_SEARCHES,
            max_output_tokens: INTERACTIVE_MAX_OUTPUT_TOKENS,
            cli_agent_turns: INTERACTIVE_CLI_AGENT_TURNS,
            is_task: false,
        }
    }

    /// The policy for a turn on a local or cloud model. Interactive turns on a
    /// local model get `LOCAL_MAX_OUTPUT_TOKENS`; tasks keep their resolved
    /// (possibly configured) values, whose default already accounts for
    /// locality in [`Self::task`].
    pub fn for_locality(self, model_is_local: bool) -> Self {
        // Only a chat's policy is settled here. A task's or a thread's was
        // resolved for its model already, configured overrides included.
        if model_is_local && self == Self::interactive() {
            Self {
                max_output_tokens: LOCAL_MAX_OUTPUT_TOKENS,
                ..self
            }
        } else {
            self
        }
    }

    /// Resolve task defaults, then global overrides, then per-task overrides.
    /// Values are clamped rather than trusted so no config can remove the
    /// runaway-loop/cost backstops. The effective values are logged by the task
    /// executor, making a clamped override diagnosable without logging content.
    /// A task on a local model defaults to `LOCAL_MAX_OUTPUT_TOKENS`, like chat
    /// on one; a configured `maxOutputTokens` still wins.
    pub fn task(
        global: &ExecutionOverrides,
        task: Option<&ExecutionOverrides>,
        model_is_local: bool,
    ) -> Self {
        let task = task.copied().unwrap_or_default();
        let pick = |local: Option<u32>, shared: Option<u32>, default| {
            local.or(shared).unwrap_or(default)
        };
        let max_iterations = pick(
            task.max_iterations,
            global.max_iterations,
            TASK_MAX_ITERATIONS,
        )
        .clamp(1, HARD_MAX_ITERATIONS);
        let max_web_searches = pick(
            task.max_web_searches,
            global.max_web_searches,
            TASK_MAX_WEB_SEARCHES,
        )
        .clamp(1, HARD_MAX_WEB_SEARCHES);
        let max_output_tokens = pick(
            task.max_output_tokens,
            global.max_output_tokens,
            if model_is_local {
                LOCAL_MAX_OUTPUT_TOKENS
            } else {
                TASK_MAX_OUTPUT_TOKENS
            },
        )
        .clamp(MIN_OUTPUT_TOKENS, HARD_MAX_OUTPUT_TOKENS);

        Self {
            max_iterations,
            max_web_searches,
            max_output_tokens,
            // `maxIterations` is the closest provider-neutral meaning for a CLI
            // that owns its loop. Interactive remains 20 via `interactive()`.
            cli_agent_turns: max_iterations,
            is_task: true,
        }
    }
}

impl ExecutionPolicy {
    /// A background thread (see `crate::threads`) works unattended for up to
    /// half an hour, so it gets a task's limits. It is still a conversation the
    /// user can open, though, so it is not a task: memory and skill proposals
    /// stay possible there, because the user can approve them in the thread.
    pub fn thread(global: &ExecutionOverrides, model_is_local: bool) -> Self {
        Self {
            is_task: false,
            ..Self::task(global, None, model_is_local)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_local_thread_keeps_its_configured_output_cap() {
        let global = ExecutionOverrides { max_output_tokens: Some(4_096), ..Default::default() };
        let thread = ExecutionPolicy::thread(&global, true);
        assert_eq!(thread.max_output_tokens, 4_096);
        assert_eq!(thread.for_locality(true).max_output_tokens, 4_096);
        // A local chat still gets the larger local budget.
        assert_eq!(
            ExecutionPolicy::interactive().for_locality(true).max_output_tokens,
            LOCAL_MAX_OUTPUT_TOKENS
        );
    }

    #[test]
    fn interactive_policy_limits() {
        assert_eq!(
            ExecutionPolicy::interactive(),
            ExecutionPolicy {
                max_iterations: 20,
                max_web_searches: 3,
                max_output_tokens: 8_192,
                cli_agent_turns: 20,
                is_task: false,
            }
        );
    }

    #[test]
    fn task_policy_is_generous_and_per_task_values_win() {
        let defaults = ExecutionPolicy::task(&ExecutionOverrides::default(), None, false);
        assert_eq!(defaults.max_iterations, 30);
        assert_eq!(defaults.max_web_searches, 10);
        assert_eq!(defaults.max_output_tokens, 16_384);
        assert!(defaults.is_task);

        let global = ExecutionOverrides {
            max_iterations: Some(40),
            max_web_searches: Some(12),
            max_output_tokens: Some(20_000),
        };
        let local = ExecutionOverrides {
            max_iterations: Some(50),
            max_web_searches: None,
            max_output_tokens: None,
        };
        let resolved = ExecutionPolicy::task(&global, Some(&local), false);
        assert_eq!(resolved.max_iterations, 50);
        assert_eq!(resolved.cli_agent_turns, 50);
        assert_eq!(resolved.max_web_searches, 12);
        assert_eq!(resolved.max_output_tokens, 20_000);
    }

    #[test]
    fn overrides_can_be_generous_but_never_unbounded_or_zero() {
        let extreme = ExecutionOverrides {
            max_iterations: Some(u32::MAX),
            max_web_searches: Some(0),
            max_output_tokens: Some(u32::MAX),
        };
        let resolved = ExecutionPolicy::task(&extreme, None, false);
        assert_eq!(resolved.max_iterations, HARD_MAX_ITERATIONS);
        assert_eq!(resolved.max_web_searches, 1);
        assert_eq!(resolved.max_output_tokens, HARD_MAX_OUTPUT_TOKENS);
    }

    #[test]
    fn local_tasks_get_the_local_output_budget_unless_configured() {
        let none = ExecutionOverrides::default();
        assert_eq!(
            ExecutionPolicy::task(&none, None, true).max_output_tokens,
            LOCAL_MAX_OUTPUT_TOKENS
        );
        assert_eq!(
            ExecutionPolicy::task(&none, None, false).max_output_tokens,
            TASK_MAX_OUTPUT_TOKENS
        );

        let configured = ExecutionOverrides {
            max_output_tokens: Some(12_000),
            ..Default::default()
        };
        assert_eq!(
            ExecutionPolicy::task(&configured, None, true).max_output_tokens,
            12_000,
            "global config wins over the local default"
        );
        assert_eq!(
            ExecutionPolicy::task(&none, Some(&configured), true).max_output_tokens,
            12_000,
            "per-task config wins over the local default"
        );
    }
}
