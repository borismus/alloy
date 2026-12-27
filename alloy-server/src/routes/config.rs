//! `/api/config` endpoints.
//!
//! Rust is the single config parser. The SPA reads its resolved, redacted
//! config here (never parsing config.yaml itself) and posts structured edits,
//! so the two sides can't drift. Writes are comment-preserving line splices,
//! mirroring what the SPA used to do in `vault.ts`.

use axum::{
    extract::State,
    routing::{get, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};

use crate::config::{
    create_config, parse_raw_config, remove_scalar, splice_scalar, update_config, validate_config,
    CliAdapter, ProviderKind,
};
use crate::{error::AppError, local, AppState};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/config", get(get_config).post(post_config))
        .route("/api/config/favorites", put(put_favorites))
        .route("/api/config/model-preferences", put(put_model_preferences))
        .route("/api/config/value", put(put_value))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClientProvider {
    id: String,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    adapter: Option<&'static str>,
    /// Resolved locality (via `local::provider_is_local`) so the SPA doesn't
    /// re-derive it.
    local: bool,
    needs_login: bool,
}

/// Config shape the SPA consumes. Provider API keys are omitted (the SPA only
/// checks provider presence); `sonioxApiKey` is included because the SPA runs
/// Soniox dictation client-side.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ClientConfig {
    version: Option<u32>,
    default_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_effort: Option<String>,
    favorite_models: Vec<String>,
    external_editor: Option<String>,
    soniox_api_key: Option<String>,
    providers: Vec<ClientProvider>,
    scheduled_task_runner: Option<String>,
    current_host: String,
    scheduler_active: bool,
    compaction: ClientCompaction,
}

/// Resolved compaction settings. The SPA shows the threshold at which older
/// turns start being folded into a summary — the limit a conversation actually
/// runs into, which is usually far below the model's context window.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClientCompaction {
    enabled: bool,
    trigger_tokens: u64,
}

fn kind_str(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::OpenaiCompatible => "openai_compatible",
        ProviderKind::Cli => "cli",
    }
}

fn adapter_str(adapter: Option<CliAdapter>) -> Option<&'static str> {
    match adapter {
        Some(CliAdapter::Claude) => Some("claude"),
        Some(CliAdapter::Codex) => Some("codex"),
        Some(CliAdapter::Agy) => Some("agy"),
        None => None,
    }
}

async fn get_config(State(state): State<AppState>) -> Result<Json<Option<ClientConfig>>, AppError> {
    Ok(Json(client_config(&state).await?))
}

/// The resolved config `/api/config` serves; also part of `/api/startup`.
pub(crate) async fn client_config(state: &AppState) -> Result<Option<ClientConfig>, AppError> {
    let path = state.vault.resolve("config.yaml")?;
    let text = match tokio::fs::read_to_string(&path).await {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(AppError::Internal(format!("Cannot read config.yaml: {e}"))),
    };
    let raw = validate_config(&text)?;
    let live = state.live.snapshot();
    let providers = raw
        .providers
        .unwrap_or_default()
        .iter()
        .map(|p| ClientProvider {
            id: p.id.clone(),
            needs_login: live.providers.needs_login(&p.id),
            kind: kind_str(p.kind),
            adapter: adapter_str(p.adapter),
            local: local::provider_is_local(p),
        })
        .collect();
    let scheduled_task_runner = raw
        .scheduled_task_runner
        .map(|value| crate::host::normalize_hostname(&value))
        .filter(|value| !value.is_empty());
    let scheduler_active = scheduled_task_runner
        .as_deref()
        .map(|runner| crate::host::is_current_host(runner, state.runner_host.as_str()))
        .unwrap_or(true)
        && state.tasks.host_lock_held();
    Ok(Some(ClientConfig {
        version: raw.version,
        default_model: raw.default_model,
        default_effort: raw.default_effort.filter(|effort| !effort.is_empty()),
        favorite_models: raw.favorite_models.unwrap_or_default(),
        external_editor: raw.external_editor,
        soniox_api_key: raw.soniox_api_key,
        providers,
        scheduled_task_runner,
        current_host: state.runner_host.as_ref().clone(),
        scheduler_active,
        compaction: ClientCompaction {
            enabled: raw
                .compaction
                .as_ref()
                .and_then(|c| c.enabled)
                .unwrap_or(true),
            trigger_tokens: raw
                .compaction
                .as_ref()
                .and_then(|c| c.trigger_tokens)
                .unwrap_or(crate::compaction::DEFAULT_TRIGGER_TOKENS),
        },
    }))
}

#[derive(Deserialize)]
struct CreateReq {
    content: String,
}

async fn post_config(
    State(state): State<AppState>,
    Json(req): Json<CreateReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    let path = state.vault.resolve("config.yaml")?;
    tokio::task::spawn_blocking(move || create_config(&path, &req.content))
        .await
        .map_err(anyhow::Error::from)??;
    Ok(Json(serde_json::json!({})))
}

async fn edit_config(
    state: AppState,
    edit: impl FnOnce(&str) -> String + Send + 'static,
) -> Result<Json<serde_json::Value>, AppError> {
    let path = state.vault.resolve("config.yaml")?;
    tokio::task::spawn_blocking(move || update_config(&path, edit))
        .await
        .map_err(anyhow::Error::from)??;
    Ok(Json(serde_json::json!({})))
}

#[derive(Deserialize)]
struct FavoritesReq {
    keys: Vec<String>,
}

async fn put_favorites(
    State(state): State<AppState>,
    Json(req): Json<FavoritesReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    edit_config(state, move |existing| {
        splice_favorites_block(existing, &render_favorites_block(&req.keys))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelPreferencesReq {
    default_model: String,
    /// The default model's effort. `null` clears it. Left out, the saved one
    /// stays for as long as the default model does.
    #[serde(default, deserialize_with = "present")]
    default_effort: Option<Option<String>>,
    favorite_models: Vec<String>,
}

/// Tells an explicit `null` (`Some(None)`) from a field left out (`None`).
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(d).map(Some)
}

async fn put_model_preferences(
    State(state): State<AppState>,
    Json(req): Json<ModelPreferencesReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if std::iter::once(&req.default_model)
        .chain(req.favorite_models.iter())
        .any(|key| key.contains('\r') || key.contains('\n'))
    {
        return Err(AppError::BadRequest(
            "model keys must be single-line values".into(),
        ));
    }

    let requested = req.default_effort.clone().flatten().filter(|e| !e.is_empty());
    if let Some(effort) = &requested {
        // Written to YAML as is, so only what provider level names look like.
        if !effort.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(AppError::BadRequest(
                "defaultEffort must be an effort level's name".into(),
            ));
        }
    }
    // A level the model doesn't take is dropped. One whose model isn't listed
    // now (its provider is unreachable) is kept: every use checks it again.
    let supported = match &requested {
        Some(effort) => state
            .model_cache
            .listed_efforts(&req.default_model, &state.live.snapshot().config)
            .await
            .is_none_or(|levels| levels.contains(effort)),
        None => false,
    };

    edit_config(state, move |existing| {
        let effort = match &req.default_effort {
            Some(_) => requested.filter(|_| supported),
            None => saved_default(existing)
                .filter(|(model, _)| *model == req.default_model)
                .and_then(|(_, effort)| effort),
        };
        splice_model_preferences(
            existing,
            &req.default_model,
            effort.as_deref(),
            &req.favorite_models,
        )
    })
    .await
}

#[derive(Deserialize)]
struct ValueReq {
    key: String,
    value: String,
}

async fn put_value(
    State(state): State<AppState>,
    Json(req): Json<ValueReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    edit_config(state, move |existing| {
        let next = splice_scalar(existing, &req.key, &req.value);
        // An effort belongs to the model it was saved with.
        let model = |text: &str| saved_default(text).map(|(model, _)| model);
        if req.key == "defaultModel" && model(existing) != model(&next) {
            return remove_scalar(&next, "defaultEffort");
        }
        next
    })
    .await
}

// --- Comment-preserving YAML line splices (ported from the SPA's vault.ts) ---

fn render_favorites_block(keys: &[String]) -> String {
    if keys.is_empty() {
        return "favoriteModels: []\n".to_string();
    }
    let lines: Vec<String> = keys.iter().map(|k| format!("  - {k}")).collect();
    format!("favoriteModels:\n{}\n", lines.join("\n"))
}

/// Replace the `favoriteModels:` block in raw YAML with `block`, consuming only
/// the following list-item lines so surrounding comments/keys survive.
fn splice_favorites_block(existing: &str, block: &str) -> String {
    if existing.trim().is_empty() {
        return block.to_string();
    }
    let lines: Vec<&str> = existing.split('\n').collect();
    let Some(start) = lines.iter().position(|l| l.starts_with("favoriteModels:")) else {
        // Prepend at the top — favorites live alongside defaultModel.
        return format!("{block}{existing}");
    };
    let mut end = start + 1;
    for line in lines.iter().skip(start + 1) {
        if line.trim_start().starts_with('-') {
            end += 1;
        } else {
            break;
        }
    }
    let before = lines[..start].join("\n");
    let after = lines[end..].join("\n");
    let before_part = if before.is_empty() {
        String::new()
    } else {
        format!("{before}\n")
    };
    format!("{before_part}{block}{after}")
}

/// The default model and effort in raw config text.
fn saved_default(text: &str) -> Option<(String, Option<String>)> {
    let raw = parse_raw_config(text).ok()?;
    Some((raw.default_model?, raw.default_effort))
}

/// Set `defaultEffort`, beside `defaultModel` when it's new, or remove it.
fn splice_default_effort(existing: &str, effort: Option<&str>) -> String {
    let Some(effort) = effort else {
        return remove_scalar(existing, "defaultEffort");
    };
    let mut lines: Vec<&str> = existing.split('\n').collect();
    let model_line = lines.iter().position(|l| l.starts_with("defaultModel:"));
    let has_effort = lines.iter().any(|l| l.starts_with("defaultEffort:"));
    let line = format!("defaultEffort: {effort}");
    match model_line {
        Some(at) if !has_effort => {
            lines.insert(at + 1, &line);
            lines.join("\n")
        }
        _ => splice_scalar(existing, "defaultEffort", effort),
    }
}

fn splice_model_preferences(
    existing: &str,
    default_model: &str,
    default_effort: Option<&str>,
    favorite_models: &[String],
) -> String {
    // A directly edited config may intentionally clear the default; preserve an
    // explicit empty string rather than writing a bare dangling YAML key.
    let default_value = if default_model.is_empty() {
        "\"\""
    } else {
        default_model
    };
    let with_default = splice_scalar(existing, "defaultModel", default_value);
    let with_effort = splice_default_effort(&with_default, default_effort);
    splice_favorites_block(&with_effort, &render_favorites_block(favorite_models))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn setup_and_settings_preserve_existing_or_unreadable_config() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::embed::build_app_state(dir.path()).await.unwrap();
        let path = dir.path().join("config.yaml");
        let initial = "version: 2\nproviders: []\n# custom settings\n";
        assert!(client_config(&state).await.unwrap().is_none());
        let setup = || {
            post_config(
                State(state.clone()),
                Json(CreateReq {
                    content: initial.into(),
                }),
            )
        };
        let (a, b) = tokio::join!(setup(), setup());
        assert_ne!(a.is_ok(), b.is_ok());
        assert!(client_config(&state).await.unwrap().is_some());
        for existing in [initial, "version: 2\nes.\nscheduledTaskRunner: host\n", ""] {
            std::fs::write(&path, existing).unwrap();
            assert!(matches!(setup().await, Err(AppError::Conflict(_))));
            if existing != initial {
                assert!(client_config(&state).await.is_err());
                assert!(put_value(
                    State(state.clone()),
                    Json(ValueReq {
                        key: "externalEditor".into(),
                        value: "system".into()
                    })
                )
                .await
                .is_err());
            }
            assert_eq!(std::fs::read_to_string(&path).unwrap(), existing);
        }
        std::fs::remove_file(&path).unwrap();
        assert!(
            put_favorites(State(state), Json(FavoritesReq { keys: vec![] }))
                .await
                .is_err()
        );
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn concurrent_settings_writes_preserve_independent_edits_and_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        create_config(&path, "version: 2\n# keep this\n").unwrap();
        let state = crate::embed::build_app_state(dir.path()).await.unwrap();
        let (a, b) = tokio::join!(
            put_value(
                State(state.clone()),
                Json(ValueReq {
                    key: "externalEditor".into(),
                    value: "obsidian".into()
                })
            ),
            put_model_preferences(
                State(state),
                Json(ModelPreferencesReq {
                    default_model: "model/a".into(),
                    default_effort: None,
                    favorite_models: vec!["model/a".into()]
                })
            )
        );
        assert!(a.is_ok() && b.is_ok());
        let text = std::fs::read_to_string(path).unwrap();
        let raw = validate_config(&text).unwrap();
        assert_eq!(raw.external_editor.as_deref(), Some("obsidian"));
        assert_eq!(raw.default_model.as_deref(), Some("model/a"));
        assert!(text.contains("# keep this"));
    }

    #[test]
    fn serializes_v2_provider_kind_and_adapters() {
        assert_eq!(
            kind_str(ProviderKind::OpenaiCompatible),
            "openai_compatible"
        );
        assert_eq!(kind_str(ProviderKind::Cli), "cli");
        assert_eq!(adapter_str(Some(CliAdapter::Claude)), Some("claude"));
        assert_eq!(adapter_str(Some(CliAdapter::Codex)), Some("codex"));
        assert_eq!(adapter_str(Some(CliAdapter::Agy)), Some("agy"));
        assert_eq!(adapter_str(None), None);
    }

    #[test]
    fn renders_favorites_block() {
        assert_eq!(render_favorites_block(&[]), "favoriteModels: []\n");
        assert_eq!(
            render_favorites_block(&["a/b".into(), "c/d".into()]),
            "favoriteModels:\n  - a/b\n  - c/d\n"
        );
    }

    #[test]
    fn splices_favorites_preserving_surrounding_lines() {
        let existing = "version: 2\nfavoriteModels:\n  - old/one\ndefaultModel: x\n# a comment\n";
        let next = splice_favorites_block(&existing, &render_favorites_block(&["new/a".into()]));
        assert!(next.contains("favoriteModels:\n  - new/a\n"));
        assert!(next.contains("defaultModel: x"));
        assert!(next.contains("# a comment"));
        assert!(!next.contains("old/one"));
    }

    #[test]
    fn prepends_favorites_when_absent() {
        let existing = "version: 2\ndefaultModel: x\n";
        let next = splice_favorites_block(&existing, &render_favorites_block(&["a/b".into()]));
        assert!(next.starts_with("favoriteModels:\n  - a/b\n"));
        assert!(next.contains("defaultModel: x"));
    }

    #[test]
    fn splices_model_preferences_together_without_losing_comments() {
        let existing = "version: 2\n# preferred models\ndefaultModel: old/default\nfavoriteModels:\n  - favorite/one\n# providers stay put\nproviders: []\n";
        let next = splice_model_preferences(existing, "new/default", None, &["favorite/one".into()]);

        assert!(next.contains("defaultModel: new/default"), "{next}");
        assert!(
            next.contains("favoriteModels:\n  - favorite/one\n"),
            "{next}"
        );
        assert!(next.contains("# preferred models"), "{next}");
        assert!(
            next.contains("# providers stay put\nproviders: []"),
            "{next}"
        );
        assert!(!next.contains("defaultModel: old/default"), "{next}");

        // Directly clearing the default writes a quoted empty scalar.
        let cleared = splice_model_preferences(existing, "", None, &[]);
        assert!(cleared.contains("defaultModel: \"\""), "{cleared}");
        assert!(cleared.contains("favoriteModels: []"), "{cleared}");
    }

    #[tokio::test]
    async fn saves_the_default_effort_with_its_model_and_never_leaves_a_stale_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let start = "version: 2\n# mine\ndefaultModel: agy-cli/neon\n# theirs\nproviders:\n  - id: agy-cli\n    kind: cli\n    adapter: agy\n";
        create_config(&path, start).unwrap();
        let state = crate::embed::build_app_state(dir.path()).await.unwrap();
        let listed = |key: &str, efforts: &[&str]| -> crate::routes::models::ModelInfo {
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
                default_effort: None,
            }
        };
        state.model_cache.set_provider(
            "agy-cli",
            vec![listed("agy-cli/neon", &["low", "high"]), listed("agy-cli/plain", &[])],
            std::time::Duration::from_secs(60),
        );
        let save = |body: serde_json::Value| {
            let req = Json(serde_json::from_value(body).unwrap());
            let state = State(state.clone());
            async { put_model_preferences(state, req).await.map(drop) }
        };
        let read = || std::fs::read_to_string(&path).unwrap();
        let effort = || validate_config(&read()).unwrap().default_effort;
        let neon = |effort: serde_json::Value| {
            serde_json::json!({ "defaultModel": "agy-cli/neon", "defaultEffort": effort, "favoriteModels": [] })
        };

        // Both in one request, side by side, and served back.
        save(neon("high".into())).await.unwrap();
        assert!(
            read().contains("# mine\ndefaultModel: agy-cli/neon\ndefaultEffort: high\n# theirs\n"),
            "{}",
            read()
        );
        let served = serde_json::to_value(client_config(&state).await.unwrap()).unwrap();
        assert_eq!(served["defaultEffort"], "high");

        // Favorites alone, from a client that doesn't send the effort, keep it.
        save(serde_json::json!({ "defaultModel": "agy-cli/neon", "favoriteModels": ["agy-cli/plain"] }))
            .await
            .unwrap();
        assert_eq!(effort().as_deref(), Some("high"));

        // Auto, or a level the model doesn't take, clears it.
        save(neon(serde_json::Value::Null)).await.unwrap();
        assert!(!read().contains("defaultEffort"), "{}", read());
        save(neon("low".into())).await.unwrap();
        save(neon("ultra".into())).await.unwrap();
        assert_eq!(effort(), None);

        // Another model without an effort clears it, through either endpoint.
        save(neon("low".into())).await.unwrap();
        save(serde_json::json!({ "defaultModel": "agy-cli/plain", "favoriteModels": [] })).await.unwrap();
        assert_eq!(effort(), None);
        save(neon("low".into())).await.unwrap();
        let value = |key: &str, value: &str| {
            let req = Json(ValueReq { key: key.into(), value: value.into() });
            let state = State(state.clone());
            async { put_value(state, req).await.map(drop) }
        };
        value("externalEditor", "system").await.unwrap();
        value("defaultModel", "agy-cli/neon").await.unwrap();
        assert_eq!(effort().as_deref(), Some("low"));
        value("defaultModel", "agy-cli/plain").await.unwrap();
        assert_eq!(effort(), None);

        // An unlisted model's levels are unknown: kept, and checked when used.
        save(serde_json::json!({ "defaultModel": "asleep/m", "defaultEffort": "high", "favoriteModels": [] }))
            .await
            .unwrap();
        assert_eq!(effort().as_deref(), Some("high"));

        // Nothing that could write other YAML gets in.
        let before = read();
        assert!(matches!(save(neon("low\nx: y".into())).await, Err(AppError::BadRequest(_))));
        assert_eq!(read(), before);
    }

    #[test]
    fn splices_scalar_in_place_and_appends() {
        let existing = "version: 2\nexternalEditor: obsidian\n# keep me\n";
        let next = splice_scalar(existing, "externalEditor", "system");
        assert!(next.contains("externalEditor: system"));
        assert!(next.contains("# keep me"));
        assert!(!next.contains("externalEditor: obsidian"));

        let appended = splice_scalar("version: 2\n", "externalEditor", "system");
        assert!(appended.contains("version: 2"));
        assert!(appended.contains("externalEditor: system"));
    }
}
