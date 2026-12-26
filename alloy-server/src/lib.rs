//! Alloy server backend.
//!
//! Phase 1 ships this as a standalone CLI binary (`alloy-serve`); the library
//! surface is kept minimal so the same code can later be embedded into the
//! Tauri shell as a sidecar/in-process server (Phase 2).

pub mod auth;
pub mod cli;
pub mod compaction;
pub mod config;
pub mod embed;
pub mod error;
pub mod execution_policy;
pub mod logging;
pub mod update_policy;
pub mod host;
pub mod live_config;
pub mod local;
pub mod notify;
pub mod providers;
pub mod routes;
pub mod skill_registry;
pub mod streaming;
pub mod tasks;
pub mod threads;
pub mod tool_loop;
pub mod tools;
pub mod turn_budget;
pub mod types;
pub mod vault;
pub mod vault_writer;
pub mod workspace;

use std::sync::{Arc, RwLock, atomic::AtomicBool};

use axum::{Router, extract::DefaultBodyLimit};
use tower_http::cors::CorsLayer;

use crate::live_config::LiveConfig;
use crate::routes::models::ModelCache;
use crate::routes::watch::WatcherChannel;
use crate::streaming::SessionRegistry;
use crate::tasks::scheduler::SchedulerHandle;
use crate::vault::Vault;

/// Shared application state available to every handler.
#[derive(Clone)]
pub struct AppState {
    pub vault: Arc<Vault>,
    pub watcher: WatcherChannel,
    pub sessions: SessionRegistry,
    /// The config and everything built from it; follows `config.yaml`.
    pub live: Arc<LiveConfig>,
    /// Live mirror of `config.shareOnNetwork`. Read by the share-gate
    /// middleware on every request so toggling the share UI takes effect
    /// without rebuilding state. `embed::set_share` flips this in lockstep
    /// with the listener rebind.
    pub share_on_network: Arc<AtomicBool>,
    pub model_cache: Arc<ModelCache>,
    /// Holds the scheduler's currently-running set so manual and scheduled
    /// execution cannot overlap for the same task.
    pub tasks: Arc<SchedulerHandle>,
    /// Normalized hostname identifying this Alloy runner in task ownership,
    /// history, and failure reports.
    pub runner_host: Arc<String>,
    /// This server's own loopback base URL (e.g. `http://127.0.0.1:3001`), set
    /// once the listener binds. The `claude-cli` provider needs it to point the
    /// Claude Code MCP client back at our `/api/mcp` endpoint. `None` until bound.
    pub self_base_url: Arc<RwLock<Option<String>>>,
    /// Background threads started with `spawn_thread`: the running set, the
    /// limit and the timeout.
    pub threads: Arc<crate::threads::ThreadRuntime>,
}

pub fn build_router(state: AppState) -> Router {
    // `very_permissive` mirrors the request origin (rather than `*`) and
    // permits credentials, methods, and headers freely. This matters in
    // WKWebView (Tauri's webview on macOS) which is stricter than Chrome
    // about how CORS preflight responses are shaped. Only Alloy's own pages
    // get this far: `auth::refuse_foreign_origin` turns the rest away first.
    let cors = CorsLayer::very_permissive();

    Router::new()
        .merge(routes::activity::router())
        .merge(routes::config::router())
        .merge(routes::fs::router())
        .merge(routes::path::router())
        .merge(routes::watch::router())
        .merge(routes::stream::router())
        // Big JSON that never streams goes compressed: startup alone is about
        // 1.5 MB, a fifth of that gzipped. Streams stay as they are.
        .merge(routes::static_files::compressed(routes::models::router()))
        .merge(routes::search::router())
        .merge(routes::static_files::compressed(routes::startup::router()))
        .merge(routes::static_files::compressed(routes::tasks::router()))
        .merge(routes::titles::router())
        .merge(routes::proposal::router())
        .merge(routes::mcp::router())
        .merge(routes::vault_files::router())
        // SPA static assets are a FALLBACK — they only run for paths with
        // no declared route. Using a fallback instead of a /{*path}
        // catch-all means OPTIONS preflight on /api/* paths doesn't end up
        // returning 405 (which would block the actual POST in WKWebView).
        .fallback_service(routes::static_files::service())
        .layer(axum::middleware::from_fn_with_state(
            state.share_on_network.clone(),
            auth::tailscale_share_gate,
        ))
        .layer(axum::middleware::from_fn(auth::ip_allowlist))
        .layer(cors)
        // Raise the request-body cap above axum's ~2MB default so image uploads
        // (base64 in JSON, ~33% larger than the raw bytes) aren't rejected with
        // 413 before the handler runs. Oversized images are downscaled at write
        // time (see routes::fs::write_file); text/stream bodies stay small.
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024))
        // Outermost, so it turns away even the CORS preflight.
        .layer(axum::middleware::from_fn(auth::refuse_foreign_origin))
        .with_state(state)
}
