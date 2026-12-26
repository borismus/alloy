//! `/api/proposal`: the user's accept or reject on a model's proposal: a change
//! to memory.md or a skill, or a thread on a cloud model started from a local
//! one. Models never write those files directly (see
//! `tools::files::propose_memory` and `propose_skill`) nor send a local
//! conversation's material to the cloud on their own (see `crate::threads`);
//! the proposal is persisted on the tool call, and accepting acts on exactly
//! what was persisted.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::post, Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::threads::ThreadSpec;
use crate::tools::files;
use crate::vault_writer::{self, ProposalKind};
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/api/proposal", post(decide))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Decision {
    conversation_id: String,
    message_id: String,
    tool_index: usize,
    accept: bool,
}

/// Proposals being decided right now. Accepting reads the proposal, acts, then
/// records the decision; without a claim, two approvals at once (two tabs, a
/// double tap) could both read it undecided and start the thread twice.
static DECIDING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

/// A proposal claimed for deciding, released when dropped unless kept.
struct Claim {
    key: String,
    keep: bool,
}

impl Claim {
    fn take(key: String) -> Option<Self> {
        // `then`, not `then_some`: a refused claim must never be built, as
        // dropping it would release the claim it lost to.
        let fresh = DECIDING.lock().unwrap().insert(key.clone());
        fresh.then(|| Self { key, keep: false })
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if !self.keep {
            DECIDING.lock().unwrap().remove(&self.key);
        }
    }
}

async fn decide(State(state): State<AppState>, Json(d): Json<Decision>) -> impl IntoResponse {
    let error = |status: StatusCode, message: String| (status, Json(json!({ "error": message })));
    let key = format!("{}/{}/{}", d.conversation_id, d.message_id, d.tool_index);
    let Some(mut claim) = Claim::take(key) else {
        return error(StatusCode::CONFLICT, "This proposal is already being decided.".into());
    };
    let proposal = match vault_writer::read_proposal(
        &state.vault,
        &d.conversation_id,
        &d.message_id,
        d.tool_index,
    )
    .await
    {
        Ok(p) => p,
        Err(e) => return error(StatusCode::NOT_FOUND, e.to_string()),
    };
    if let Some(decision) = proposal.decision {
        let subject = match proposal.kind {
            ProposalKind::File { .. } => "change",
            ProposalKind::Thread { .. } => "thread",
            ProposalKind::Workspace { .. } => "VM thread",
        };
        return error(StatusCode::CONFLICT, format!("This {subject} was already {decision}."));
    }
    let (decision, subject) = match (d.accept, proposal.kind) {
        (false, ProposalKind::File { path, .. }) => ("rejected", path),
        (false, ProposalKind::Thread { title, .. }) => ("rejected", format!("Thread \"{title}\"")),
        (false, ProposalKind::Workspace { title, .. }) => ("rejected", format!("VM thread \"{title}\"")),
        (true, ProposalKind::File { path, content }) => {
            let tools = state.live.snapshot().tools.clone();
            let applied = if path == "memory.md" {
                files::apply_memory(&tools, &content).await
            } else {
                files::apply_skill(&tools, &path, &content).await
            };
            if let Err(e) = applied {
                return error(StatusCode::INTERNAL_SERVER_ERROR, e);
            }
            ("accepted", path)
        }
        (true, ProposalKind::Thread { title, brief, model, effort }) => {
            // The user approved exactly this brief going to this cloud model.
            // A refusal (three threads already running) leaves the proposal
            // open, so it can be accepted again once one finishes.
            let spec = ThreadSpec {
                parent_id: d.conversation_id.clone(),
                title: title.clone(),
                brief,
                model,
                cloud_trust_only: true,
                private: false,
                workspace: None,
                effort,
            };
            if let Err(e) = state.threads.spawn(spec).await {
                return error(StatusCode::CONFLICT, e);
            }
            ("accepted", format!("Thread \"{title}\""))
        }
        (true, ProposalKind::Workspace { title, brief, model, repo, effort }) => {
            // The user approved this brief, for this agent in a VM, with push
            // access to this repository.
            if let Some(repo) = repo.as_deref().filter(|r| !crate::workspace::valid_repo(r)) {
                return error(StatusCode::BAD_REQUEST, format!("{repo} isn't a GitHub repository name."));
            }
            let spec = ThreadSpec {
                parent_id: d.conversation_id.clone(),
                title: title.clone(),
                brief,
                model,
                cloud_trust_only: true,
                private: false,
                workspace: Some(crate::workspace::WorkspaceHeader { agent: "claude".into(), repo }),
                effort,
            };
            if let Err(e) = state.threads.spawn(spec).await {
                return error(StatusCode::CONFLICT, e);
            }
            ("accepted", format!("VM thread \"{title}\""))
        }
    };
    if let Err(e) = vault_writer::record_proposal_decision(
        &state.vault,
        &d.conversation_id,
        &d.message_id,
        d.tool_index,
        decision,
    )
    .await
    {
        // An accepted change is already written, or the thread started; say so
        // rather than implying nothing happened. Stay claimed, so a retry
        // can't act a second time on what still reads as undecided.
        claim.keep = true;
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{subject} was {decision}, but recording it on the conversation failed: {e}"),
        );
    }
    (StatusCode::OK, Json(json!({ "decision": decision })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proposal_can_be_decided_by_one_request_at_a_time() {
        let first = Claim::take("c/m/0".into()).unwrap();
        assert!(Claim::take("c/m/0".into()).is_none(), "a second approval waits its turn");
        assert!(Claim::take("c/m/1".into()).is_some(), "other proposals are unaffected");
        drop(first);
        let mut again = Claim::take("c/m/0".into()).unwrap();
        again.keep = true;
        drop(again);
        assert!(Claim::take("c/m/0".into()).is_none(), "a kept claim is never released");
    }
}
