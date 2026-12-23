//! `/api/proposal`: the user's accept or reject on a model's proposal: a change
//! to memory.md or a skill, or a thread on a cloud model started from a local
//! one. Models never write those files directly (see
//! `tools::files::propose_memory` and `propose_skill`) nor send a local
//! conversation's material to the cloud on their own (see `crate::threads`);
//! the proposal is persisted on the tool call, and accepting acts on exactly
//! what was persisted.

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

async fn decide(State(state): State<AppState>, Json(d): Json<Decision>) -> impl IntoResponse {
    let error = |status: StatusCode, message: String| (status, Json(json!({ "error": message })));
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
        };
        return error(StatusCode::CONFLICT, format!("This {subject} was already {decision}."));
    }
    let (decision, subject) = match (d.accept, proposal.kind) {
        (false, ProposalKind::File { path, .. }) => ("rejected", path),
        (false, ProposalKind::Thread { title, .. }) => ("rejected", format!("Thread \"{title}\"")),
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
        (true, ProposalKind::Thread { title, brief, model }) => {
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
            };
            if let Err(e) = state.threads.spawn(spec).await {
                return error(StatusCode::CONFLICT, e);
            }
            ("accepted", format!("Thread \"{title}\""))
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
        // rather than implying nothing happened.
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{subject} was {decision}, but recording it on the conversation failed: {e}"),
        );
    }
    (StatusCode::OK, Json(json!({ "decision": decision })))
}
