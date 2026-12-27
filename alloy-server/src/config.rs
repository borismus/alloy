//! Load and interpret `config.yaml` (the v2 schema) from the vault.
//!
//! v2 keeps the v1 camelCase, providers-only shape but unifies subscription CLI
//! providers as `kind: cli` plus `adapter: claude | codex`. There is intentionally
//! no automatic migration: old flat-key configs, v1 configs, and old CLI kinds
//! fail loudly with actionable guidance.

use std::path::Path;

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RawConfig {
    /// Schema version. v2 requires `version: 2`.
    #[serde(default)]
    pub version: Option<u32>,

    #[serde(default)]
    pub default_model: Option<String>,
    /// The effort level new work on `defaultModel` starts at; unset uses the
    /// model's own default. Meaningless for any other model.
    #[serde(default)]
    pub default_effort: Option<String>,

    // SPA-facing UI fields. The Rust model layer doesn't use these, but the
    // single config parser must surface them to the SPA via `GET /api/config`.
    #[serde(default)]
    pub favorite_models: Option<Vec<String>>,
    #[serde(default)]
    pub external_editor: Option<String>,

    #[serde(default)]
    pub providers: Option<Vec<ProviderConfig>>,

    #[serde(default)]
    pub serper_api_key: Option<String>,
    #[serde(default)]
    pub soniox_api_key: Option<String>,

    #[serde(default)]
    pub share_on_network: Option<bool>,
    #[serde(default)]
    pub share_port: Option<u16>,

    /// Hostname of the single Alloy server that owns automatic cron execution
    /// for this synced vault. Manual Run now remains available on every host.
    #[serde(default)]
    pub scheduled_task_runner: Option<String>,

    /// External directories that local (on-device / trusted) models may read
    /// but cloud models may not — see [`PrivateDir`] and `tools::private`.
    #[serde(default)]
    pub private_read_only_dirs: Option<Vec<PrivateDir>>,

    /// Grouped external-service credentials (email, and later search/dictation).
    #[serde(default)]
    pub services: Option<RawServices>,

    #[serde(default)]
    pub compaction: Option<RawCompaction>,

    /// Global overrides for unattended task turns. Ordinary conversations never
    /// read these values; individual tasks may override them again.
    #[serde(default)]
    pub task_execution: Option<crate::execution_policy::ExecutionOverrides>,

    /// Settings for VM threads (`spawn_vm_thread`, `crate::workspace`). The
    /// tool is offered wherever a VM can run and a Claude token is set; this
    /// block is only needed to give tasks a GitHub repository.
    #[serde(default)]
    pub workspaces: Option<WorkspacesConfig>,
}

/// `workspaces:` block. See `crate::workspace`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspacesConfig {
    /// Where task folders live, outside the vault. Default:
    /// `~/Library/Application Support/Alloy/workspaces`.
    #[serde(default)]
    pub root: Option<String>,
    /// The GitHub App a workspace pushes and opens pull requests as. Without
    /// it, a workspace can't be given a repository.
    #[serde(default)]
    pub github_app: Option<GithubAppConfig>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GithubAppConfig {
    pub app_id: u64,
    /// The App's private key (`.pem`). Keep it outside the vault.
    pub private_key_path: String,
}

/// `services:` block. Concern-grouped credentials for outbound integrations.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RawServices {
    #[serde(default)]
    pub email: Option<RawEmail>,
}

/// `services.email:` — transactional email for task notifications. Only Resend
/// is supported today.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RawEmail {
    /// Provider id. Must be `resend` (the only supported provider).
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Verified sender, e.g. `Alloy <alloy@example.com>`.
    #[serde(default)]
    pub from: Option<String>,
    /// One or more recipients (a single address or a list).
    #[serde(default)]
    pub to: Option<StringOrVec>,
}

/// Accept a scalar or a sequence for fields like `to:` that are naturally one
/// value but occasionally several.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum StringOrVec {
    One(String),
    Many(Vec<String>),
}

impl StringOrVec {
    fn into_vec(self) -> Vec<String> {
        match self {
            StringOrVec::One(s) => vec![s],
            StringOrVec::Many(v) => v,
        }
    }
}

/// A private read-only directory mounted for local models under
/// `private/<alias>/`. `path` is an absolute path outside the vault (e.g. a
/// separate Obsidian vault); local models read it via the mount, cloud models
/// can't reach it or learn it exists.
/// Who may read a read-only mount.
///
/// Defaults to [`Audience::Local`], so an entry written before this field
/// existed — or one whose `audience` a reader doesn't understand — stays
/// local-only. The risky value always has to be asked for explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Audience {
    /// Local/trusted models only. Cloud providers can't read it or learn it exists.
    #[default]
    Local,
    /// Every model, including cloud providers. Still read-only.
    All,
}

impl Audience {
    /// Whether a caller of this trust level may read the mount.
    pub fn allows(self, caller_is_local: bool) -> bool {
        matches!(self, Audience::All) || caller_is_local
    }
}

// `deny_unknown_fields` only here: a typo like `audiance: all` would otherwise
// be ignored, leaving the mount local-only while the user believed they had
// shared it. Silence is the safe direction, but it's a confusing one, and this
// block is small and security-relevant enough to be strict about.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrivateDir {
    pub alias: String,
    pub path: std::path::PathBuf,
    /// Who may read this mount. Omitted means local-only.
    #[serde(default)]
    pub audience: Audience,
    /// Subpaths (relative to `path`) to skip when a local model lists/searches
    /// this mount — e.g. the nested Alloy vault, so chat history isn't scanned.
    #[serde(default)]
    pub exclude_dirs: Vec<String>,
    /// Human description of what this mount holds, surfaced to local models so
    /// they know it's the user's real notes (vs. the app's own `notes/`).
    #[serde(default)]
    pub description: Option<String>,
}

/// Raw `compaction:` block from config.yaml.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RawCompaction {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub trigger_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    pub id: String,
    pub kind: ProviderKind,
    /// Required for `kind: cli`; forbidden for `openai_compatible`.
    #[serde(default)]
    pub adapter: Option<CliAdapter>,
    #[serde(default)]
    pub base_url: Option<String>,
    /// API key for HTTP providers. CLI adapters authenticate through their host
    /// CLI login, so this defaults to empty.
    #[serde(default)]
    pub api_key: String,
    /// Optional executable override for a CLI adapter. Each adapter otherwise
    /// resolves its conventional binary (`claude` or `codex`) from known install
    /// locations and PATH.
    #[serde(default)]
    pub command: Option<String>,
    /// Optional `claude setup-token` value. Valid only with `adapter: claude`;
    /// injected as `CLAUDE_CODE_OAUTH_TOKEN` for subscription billing.
    #[serde(default)]
    pub oauth_token: Option<String>,
    /// Explicit privacy/offline trust boundary. Only `local: true` marks an
    /// on-device / private-LAN endpoint as local (padlock badge, private-dir
    /// access, offline tolerance); false or omitted is cloud. Valid only for
    /// `openai_compatible`; CLI adapters always send prompts to the cloud.
    #[serde(default)]
    pub local: Option<bool>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    OpenaiCompatible,
    Cli,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CliAdapter {
    Claude,
    Codex,
    Agy,
}

/// Resolved email-notification settings. `Some` only when `services.email` is
/// fully specified for a supported provider (Resend).
#[derive(Debug, Clone, PartialEq)]
pub struct EmailConfig {
    pub api_key: String,
    pub from: String,
    pub to: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub default_model: Option<String>,
    /// See `RawConfig::default_effort`.
    pub default_effort: Option<String>,
    pub providers: Vec<ProviderConfig>,
    pub serper_api_key: Option<String>,
    pub soniox_api_key: Option<String>,
    /// Email notifications for scheduled tasks (Resend). `None` when unconfigured.
    pub email: Option<EmailConfig>,
    /// If true, also bind a public listener on `share_port` so other
    /// devices on the local network (or Tailnet) can reach the SPA.
    pub share_on_network: bool,
    /// Port for the public listener when `share_on_network` is true.
    pub share_port: u16,
    /// Normalized hostname assigned to automatic scheduled-task execution.
    /// None preserves legacy behavior (every host schedules) until an owner is
    /// explicitly selected.
    pub scheduled_task_runner: Option<String>,
    /// External read-only dirs local models may read (mounted at `private/<alias>/`).
    /// Validated against the vault root at bootstrap (see `validate_private_dirs`).
    pub private_read_only_dirs: Vec<PrivateDir>,
    /// Auto-compaction settings (see compaction.rs).
    pub compaction: crate::compaction::CompactionSettings,
    /// Optional global limits for scheduled and manual task runs.
    pub task_execution: crate::execution_policy::ExecutionOverrides,
    /// `None` unless `workspaces:` is set.
    pub workspaces: Option<WorkspacesConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_model: None,
            default_effort: None,
            providers: Vec::new(),
            serper_api_key: None,
            soniox_api_key: None,
            email: None,
            share_on_network: false,
            share_port: 3001,
            scheduled_task_runner: None,
            private_read_only_dirs: Vec::new(),
            compaction: crate::compaction::CompactionSettings::default(),
            task_execution: crate::execution_policy::ExecutionOverrides::default(),
            workspaces: None,
        }
    }
}

/// Legacy (pre-0.4) top-level keys. Their presence means the config predates the
/// v1 schema; we refuse to load rather than silently drop the user's providers.
const LEGACY_KEYS: &[&str] = &[
    "OPENROUTER_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "XAI_API_KEY",
    "CLAUDE_SUBSCRIPTION",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_PATH",
    "SERPER_API_KEY",
    "SONIOX_API_KEY",
    "default_model",
];

/// Fail loudly if `text` is a pre-0.4 config. There is no automatic migration;
/// the message points at the current v2 shape so the user can update by hand.
fn detect_legacy_format(text: &str) -> anyhow::Result<()> {
    let value: serde_yaml::Value = match serde_yaml::from_str(text) {
        Ok(v) => v,
        Err(_) => return Ok(()), // parse errors surface later with a better message
    };
    if let serde_yaml::Value::Mapping(map) = value {
        let found: Vec<&str> = LEGACY_KEYS
            .iter()
            .copied()
            .filter(|k| map.contains_key(serde_yaml::Value::String((*k).to_string())))
            .collect();
        if !found.is_empty() {
            anyhow::bail!(
                "config.yaml uses the old pre-0.4 format (found: {}). Current Alloy uses a \
                 single camelCase schema with all models under a `providers:` list, e.g.:\n\
                 \n\
                 version: 2\n\
                 defaultModel: openrouter/anthropic/claude-opus-4-6\n\
                 providers:\n\
                 \x20\x20- id: openrouter\n\
                 \x20\x20\x20\x20kind: openai_compatible\n\
                 \x20\x20\x20\x20baseUrl: https://openrouter.ai/api/v1\n\
                 \x20\x20\x20\x20apiKey: sk-or-...\n\
                 \x20\x20- id: mlx\n\
                 \x20\x20\x20\x20kind: openai_compatible\n\
                 \x20\x20\x20\x20baseUrl: http://your-mac.local:8000/v1\n\
                 \x20\x20\x20\x20local: true\n\
                 \n\
                 Update config.yaml to this shape and restart.",
                found.join(", ")
            );
        }
    }
    Ok(())
}

/// Parse and validate the single canonical config schema. Shared by startup and
/// `/api/config` so the backend never has two definitions of a valid config.
pub(crate) fn parse_raw_config(text: &str) -> anyhow::Result<RawConfig> {
    detect_legacy_format(text)?;

    // Inspect the untyped YAML first so removed v1 CLI kinds get a useful error
    // instead of Serde's generic "unknown variant" diagnostic.
    let value: serde_yaml::Value = serde_yaml::from_str(text)?;
    let map = value
        .as_mapping()
        .ok_or_else(|| anyhow::anyhow!("config.yaml must be a YAML mapping"))?;
    if let Some(providers) = map
        .get(serde_yaml::Value::String("providers".into()))
        .and_then(serde_yaml::Value::as_sequence)
    {
        for provider in providers {
            let Some(provider) = provider.as_mapping() else { continue };
            let kind = provider
                .get(serde_yaml::Value::String("kind".into()))
                .and_then(serde_yaml::Value::as_str);
            let replacement = match kind {
                Some("cli_claude") => Some("claude"),
                Some("cli_codex") => Some("codex"),
                _ => None,
            };
            if let Some(adapter) = replacement {
                anyhow::bail!(
                    "config.yaml uses removed config v1 provider kind '{}'. Alloy config v2 uses:\n\
                     version: 2\n\
                     providers:\n\
                     \x20\x20- id: {}-cli\n\
                     \x20\x20\x20\x20kind: cli\n\
                     \x20\x20\x20\x20adapter: {}\n\
                     Update config.yaml and restart.",
                    kind.unwrap(),
                    adapter,
                    adapter,
                );
            }
        }
    }

    let version = map
        .get(serde_yaml::Value::String("version".into()))
        .and_then(serde_yaml::Value::as_u64);
    if version != Some(2) {
        match version {
            Some(v) => anyhow::bail!(
                "config.yaml has version: {v}; Alloy requires config version: 2. Update the version and replace CLI provider kinds with `kind: cli` plus `adapter: claude | codex`, then restart."
            ),
            None => anyhow::bail!(
                "config.yaml is missing `version: 2`. Add it at the top and use `kind: cli` plus `adapter: claude | codex` for subscription CLI providers, then restart."
            ),
        }
    }

    let raw: RawConfig = serde_yaml::from_value(value)?;
    for provider in raw.providers.as_deref().unwrap_or_default() {
        match provider.kind {
            ProviderKind::OpenaiCompatible if provider.adapter.is_some() => anyhow::bail!(
                "provider '{}': `adapter` is valid only with `kind: cli`",
                provider.id
            ),
            ProviderKind::Cli if provider.adapter.is_none() => anyhow::bail!(
                "provider '{}': `kind: cli` requires `adapter: claude`, `adapter: codex`, or `adapter: agy`",
                provider.id
            ),
            ProviderKind::Cli if provider.local.is_some() => anyhow::bail!(
                "provider '{}': `local` is valid only with `kind: openai_compatible`; CLI adapters are always cloud",
                provider.id
            ),
            ProviderKind::Cli
                if provider.adapter != Some(CliAdapter::Claude)
                    && provider.oauth_token.as_deref().is_some_and(|s| !s.trim().is_empty()) =>
            {
                anyhow::bail!(
                    "provider '{}': `oauthToken` is supported only by `adapter: claude`",
                    provider.id
                )
            }
            _ => {}
        }
    }
    Ok(raw)
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let raw_text = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("Failed to read {}: {}", path.display(), e))?;
        let raw = parse_raw_config(&raw_text)
            .map_err(|e| anyhow::anyhow!("Failed to parse {}: {}", path.display(), e))?;
        Ok(Self::from_raw(raw))
    }

    fn from_raw(raw: RawConfig) -> Self {
        let providers = raw.providers.unwrap_or_default();

        if providers.is_empty() {
            tracing::warn!(
                "No providers configured. Add a `providers:` block to config.yaml."
            );
        } else {
            for p in &providers {
                tracing::info!("provider configured: {} ({:?})", p.id, p.kind);
            }
        }

        let compaction = {
            let defaults = crate::compaction::CompactionSettings::default();
            match raw.compaction {
                Some(c) => crate::compaction::CompactionSettings {
                    enabled: c.enabled.unwrap_or(defaults.enabled),
                    trigger_tokens: c.trigger_tokens.unwrap_or(defaults.trigger_tokens),
                },
                None => defaults,
            }
        };

        // Lexically normalize each private-dir path (collapse `.`/`..`). Filesystem
        // validation (absolute + outside the vault) is deferred to
        // `validate_private_dirs`, which runs at bootstrap where the vault root is
        // known — this keeps `from_raw` I/O-free for tests.
        let private_read_only_dirs = raw
            .private_read_only_dirs
            .into_iter()
            .flatten()
            .map(|d| PrivateDir {
                alias: d.alias,
                path: crate::vault::normalize_path(&d.path),
                exclude_dirs: d.exclude_dirs,
                description: d.description,
                audience: d.audience,
            })
            .collect();

        let email = resolve_email(raw.services.and_then(|s| s.email));

        Self {
            default_model: raw.default_model,
            default_effort: raw.default_effort,
            providers,
            serper_api_key: raw.serper_api_key,
            soniox_api_key: raw.soniox_api_key,
            email,
            share_on_network: raw.share_on_network.unwrap_or(false),
            share_port: raw.share_port.unwrap_or(3001),
            scheduled_task_runner: raw
                .scheduled_task_runner
                .map(|value| crate::host::normalize_hostname(&value))
                .filter(|value| !value.is_empty()),
            private_read_only_dirs,
            compaction,
            task_execution: raw.task_execution.unwrap_or_default(),
            workspaces: raw.workspaces,
        }
    }

    /// Enforce the external-only invariant on `private_read_only_dirs` once the
    /// vault root is known: drop (with a warning) any entry whose path isn't
    /// absolute, doesn't exist, or lives inside the vault. Runs at bootstrap in
    /// both the standalone (`main.rs`) and Tauri-embedded (`embed.rs`) paths.
    pub fn validate_private_dirs(&mut self, vault_root: &Path) {
        self.private_read_only_dirs.retain(|d| {
            if !d.path.is_absolute() {
                tracing::warn!(
                    "privateReadOnlyDirs: dropping '{}' — path must be absolute: {}",
                    d.alias,
                    d.path.display()
                );
                return false;
            }
            match d.path.canonicalize() {
                Ok(canon) => {
                    if canon.starts_with(vault_root) {
                        tracing::warn!(
                            "privateReadOnlyDirs: dropping '{}' — path is inside the vault (must be external): {}",
                            d.alias,
                            d.path.display()
                        );
                        return false;
                    }
                    true
                }
                Err(e) => {
                    tracing::warn!(
                        "privateReadOnlyDirs: dropping '{}' — path does not exist or is unreadable ({}): {}",
                        d.alias,
                        e,
                        d.path.display()
                    );
                    false
                }
            }
        });

        // An alias is a mount's address; two mounts answering to one name would
        // make which file a model reads depend on config order.
        let mut seen: Vec<String> = Vec::new();
        self.private_read_only_dirs.retain(|d| {
            if seen.contains(&d.alias) {
                tracing::warn!(
                    "privateReadOnlyDirs: dropping duplicate alias '{}' ({})",
                    d.alias,
                    d.path.display()
                );
                return false;
            }
            seen.push(d.alias.clone());
            true
        });

        self.log_read_only_mounts();
    }

    /// Record the effective mounts at startup, naming the audience in full.
    ///
    /// A mount that cloud providers can read is the one setting here whose
    /// mistakes are irreversible, so it is stated plainly rather than inferred
    /// from a prefix — including when it is nested inside a local-only mount,
    /// which is legitimate (a published subfolder) but is also the only shape
    /// that widens access rather than narrowing it.
    fn log_read_only_mounts(&self) {
        for d in &self.private_read_only_dirs {
            let Ok(canon) = d.path.canonicalize() else {
                continue;
            };
            let prefix = crate::tools::mounts::prefix_for(d.audience);
            match d.audience {
                Audience::Local => tracing::info!(
                    "read-only mount: {}{} -> {} (local models only)",
                    prefix,
                    d.alias,
                    canon.display()
                ),
                Audience::All => {
                    let nested_in = self
                        .private_read_only_dirs
                        .iter()
                        .filter(|p| p.alias != d.alias && p.audience == Audience::Local)
                        .find_map(|p| {
                            let pc = p.path.canonicalize().ok()?;
                            (canon.starts_with(&pc) && canon != pc).then_some(p.alias.clone())
                        });
                    match nested_in {
                        Some(parent) => tracing::warn!(
                            "read-only mount: {}{} -> {} — READABLE BY ALL MODELS, INCLUDING CLOUD (nested inside local-only '{}')",
                            prefix,
                            d.alias,
                            canon.display(),
                            parent
                        ),
                        None => tracing::warn!(
                            "read-only mount: {}{} -> {} — READABLE BY ALL MODELS, INCLUDING CLOUD",
                            prefix,
                            d.alias,
                            canon.display()
                        ),
                    }
                }
            }
        }
    }
}

/// Resolve `services.email` into a usable `EmailConfig`. Returns `None` (and
/// warns on partial config) unless the provider is Resend and api_key/from/to
/// are all present, so a half-filled block silently degrades to "no email".
fn resolve_email(raw: Option<RawEmail>) -> Option<EmailConfig> {
    let raw = raw?;
    let provider = raw.provider.as_deref().unwrap_or("resend").to_lowercase();
    if provider != "resend" {
        tracing::warn!(
            "services.email: unsupported provider '{}' (only 'resend' is supported) — email disabled",
            provider
        );
        return None;
    }
    let api_key = raw.api_key.filter(|s| !s.trim().is_empty());
    let from = raw.from.filter(|s| !s.trim().is_empty());
    let to: Vec<String> = raw
        .to
        .map(StringOrVec::into_vec)
        .unwrap_or_default()
        .into_iter()
        .filter(|s| !s.trim().is_empty())
        .collect();
    match (api_key, from) {
        (Some(api_key), Some(from)) if !to.is_empty() => {
            Some(EmailConfig { api_key, from, to })
        }
        _ => {
            tracing::warn!(
                "services.email: incomplete (need apiKey, from, and at least one to) — email disabled"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(cfg: &Config) -> Vec<&str> {
        cfg.providers.iter().map(|p| p.id.as_str()).collect()
    }

    #[test]
    fn parses_v2_providers_with_camelcase_keys() {
        let raw = parse_raw_config(
            "version: 2\n\
             defaultModel: openrouter/anthropic/claude-opus-4-6\n\
             providers:\n\
             \x20\x20- id: openrouter\n\
             \x20\x20\x20\x20kind: openai_compatible\n\
             \x20\x20\x20\x20baseUrl: https://openrouter.ai/api/v1\n\
             \x20\x20\x20\x20apiKey: sk-or-test\n\
             \x20\x20- id: mlx\n\
             \x20\x20\x20\x20kind: openai_compatible\n\
             \x20\x20\x20\x20baseUrl: http://smus-m4.local:8000/v1\n\
             \x20\x20\x20\x20local: true\n",
        )
        .unwrap();
        let cfg = Config::from_raw(raw);
        assert_eq!(ids(&cfg), vec!["openrouter", "mlx"]);
        assert_eq!(cfg.default_model.as_deref(), Some("openrouter/anthropic/claude-opus-4-6"));
        assert_eq!(cfg.providers[0].base_url.as_deref(), Some("https://openrouter.ai/api/v1"));
        assert_eq!(cfg.providers[0].api_key, "sk-or-test");
        assert_eq!(cfg.providers[0].local, None);
        assert_eq!(cfg.providers[1].local, Some(true));
    }

    #[test]
    fn scheduled_task_runner_normalizes_shared_hostname() {
        let raw = parse_raw_config(
            "version: 2\nscheduledTaskRunner: SMUSMINI.local.\nproviders: []\n",
        )
        .unwrap();
        let cfg = Config::from_raw(raw);
        assert_eq!(cfg.scheduled_task_runner.as_deref(), Some("smusmini"));
    }

    #[test]
    fn cli_adapters_parse() {
        let raw = parse_raw_config(
            "version: 2\nproviders:\n  - id: claude-cli\n    kind: cli\n    adapter: claude\n    oauthToken: sk-ant-oat-xyz\n  - id: codex-cli\n    kind: cli\n    adapter: codex\n  - id: agy-cli\n    kind: cli\n    adapter: agy\n",
        )
        .unwrap();
        let cfg = Config::from_raw(raw);
        assert_eq!(ids(&cfg), vec!["claude-cli", "codex-cli", "agy-cli"]);
        assert_eq!(cfg.providers[0].kind, ProviderKind::Cli);
        assert_eq!(cfg.providers[0].adapter, Some(CliAdapter::Claude));
        assert_eq!(cfg.providers[0].oauth_token.as_deref(), Some("sk-ant-oat-xyz"));
        assert_eq!(cfg.providers[1].adapter, Some(CliAdapter::Codex));
        assert_eq!(cfg.providers[2].adapter, Some(CliAdapter::Agy));
    }

    #[test]
    fn empty_v2_config_has_no_providers() {
        let raw = parse_raw_config("version: 2\n").unwrap();
        let cfg = Config::from_raw(raw);
        assert!(cfg.providers.is_empty());
    }

    #[test]
    fn rejects_old_config_formats_and_invalid_cli_shapes() {
        assert!(detect_legacy_format("OPENROUTER_API_KEY: sk-or-test\n").is_err());
        assert!(detect_legacy_format("CLAUDE_SUBSCRIPTION: true\n").is_err());
        assert!(detect_legacy_format("default_model: openrouter/x\n").is_err());
        assert!(detect_legacy_format("SONIOX_API_KEY: s\n").is_err());

        let old_claude = parse_raw_config(
            "version: 1\nproviders:\n  - id: claude-cli\n    kind: cli_claude\n",
        )
        .unwrap_err()
        .to_string();
        assert!(old_claude.contains("kind: cli"));
        assert!(old_claude.contains("adapter: claude"));
        assert!(parse_raw_config("version: 1\nproviders: []\n").is_err());
        assert!(parse_raw_config("providers: []\n").is_err());
        assert!(parse_raw_config(
            "version: 2\nproviders:\n  - id: broken\n    kind: cli\n"
        )
        .is_err());
        assert!(parse_raw_config(
            "version: 2\nproviders:\n  - id: broken\n    kind: openai_compatible\n    adapter: claude\n"
        )
        .is_err());
        assert!(parse_raw_config(
            "version: 2\nproviders:\n  - id: broken\n    kind: cli\n    adapter: codex\n    oauthToken: nope\n"
        )
        .is_err());
        assert!(parse_raw_config(
            "version: 2\nproviders:\n  - id: broken\n    kind: cli\n    adapter: agy\n    oauthToken: nope\n"
        )
        .is_err());
        assert!(parse_raw_config(
            "version: 2\nproviders:\n  - id: broken\n    kind: cli\n    adapter: agy\n    local: true\n"
        )
        .is_err());
        assert!(parse_raw_config(
            "version: 2\nproviders:\n  - id: broken\n    kind: cli\n    adapter: claude\n    local: true\n"
        )
        .is_err());

        // A clean v2 config passes both legacy detection and full parsing.
        let clean = "version: 2\nproviders:\n  - id: openrouter\n    kind: openai_compatible\n";
        assert!(detect_legacy_format(clean).is_ok());
        assert!(parse_raw_config(clean).is_ok());
    }

    #[test]
    fn email_resolves_only_when_complete_and_supported() {
        // Complete Resend block, `to` as a scalar, camelCase apiKey.
        let cfg = Config::from_raw(
            serde_yaml::from_str(
                "services:\n  email:\n    provider: resend\n    apiKey: re_x\n    from: Alloy <a@b.com>\n    to: you@example.com\n",
            )
            .unwrap(),
        );
        let email = cfg.email.expect("email configured");
        assert_eq!(email.api_key, "re_x");
        assert_eq!(email.from, "Alloy <a@b.com>");
        assert_eq!(email.to, vec!["you@example.com"]);

        // `to` as a list.
        let cfg = Config::from_raw(
            serde_yaml::from_str(
                "services:\n  email:\n    provider: resend\n    apiKey: re_x\n    from: a@b.com\n    to: [one@x.com, two@x.com]\n",
            )
            .unwrap(),
        );
        assert_eq!(cfg.email.unwrap().to, vec!["one@x.com", "two@x.com"]);

        // Missing `to` → disabled.
        let cfg = Config::from_raw(
            serde_yaml::from_str(
                "services:\n  email:\n    provider: resend\n    apiKey: re_x\n    from: a@b.com\n",
            )
            .unwrap(),
        );
        assert!(cfg.email.is_none());

        // Unsupported provider → disabled.
        let cfg = Config::from_raw(
            serde_yaml::from_str(
                "services:\n  email:\n    provider: sendgrid\n    apiKey: sg\n    from: a@b.com\n    to: you@x.com\n",
            )
            .unwrap(),
        );
        assert!(cfg.email.is_none());
    }

    /// Existing configs predate `audience`, and the mounts they describe are
    /// private. Parsing one must not quietly widen access.
    #[test]
    fn omitted_audience_is_local_so_existing_configs_do_not_change_meaning() {
        let raw: RawConfig = serde_yaml::from_str(
            "privateReadOnlyDirs:\n  - alias: notes\n    path: /Users/x/Notes\n    excludeDirs: [PromptBox]\n",
        )
        .unwrap();
        let cfg = Config::from_raw(raw);
        assert_eq!(cfg.private_read_only_dirs[0].audience, Audience::Local);
        assert!(!cfg.private_read_only_dirs[0].audience.allows(false));
        assert!(cfg.private_read_only_dirs[0].audience.allows(true));
    }

    #[test]
    fn audience_all_is_opt_in_and_readable_by_cloud() {
        let raw: RawConfig = serde_yaml::from_str(
            "privateReadOnlyDirs:\n  - alias: public\n    path: /Users/x/Notes/Public\n    audience: all\n",
        )
        .unwrap();
        let cfg = Config::from_raw(raw);
        assert_eq!(cfg.private_read_only_dirs[0].audience, Audience::All);
        assert!(cfg.private_read_only_dirs[0].audience.allows(false));
    }

    /// A misspelled key or value must fail loudly. Serde would otherwise ignore
    /// `audiance:` entirely, leaving the user convinced they had shared a folder
    /// that stayed private — safe, but silently wrong in a confusing direction.
    #[test]
    fn misspelled_audience_key_or_value_is_rejected() {
        let typo_key: Result<RawConfig, _> = serde_yaml::from_str(
            "privateReadOnlyDirs:\n  - alias: public\n    path: /p\n    audiance: all\n",
        );
        assert!(typo_key.is_err(), "unknown key must not be silently ignored");

        let typo_value: Result<RawConfig, _> = serde_yaml::from_str(
            "privateReadOnlyDirs:\n  - alias: public\n    path: /p\n    audience: everyone\n",
        );
        assert!(typo_value.is_err(), "unknown audience must not parse");
    }

    #[test]
    fn duplicate_aliases_are_dropped_so_one_name_means_one_mount() {
        let mut cfg = Config {
            private_read_only_dirs: vec![
                PrivateDir {
                    alias: "notes".into(),
                    path: std::env::temp_dir(),
                    exclude_dirs: vec![],
                    description: None,
                    audience: Audience::Local,
                },
                PrivateDir {
                    alias: "notes".into(),
                    path: std::env::temp_dir(),
                    exclude_dirs: vec![],
                    description: None,
                    audience: Audience::All,
                },
            ],
            ..Config::default()
        };
        cfg.validate_private_dirs(std::path::Path::new("/nonexistent-vault"));
        assert_eq!(cfg.private_read_only_dirs.len(), 1);
        assert_eq!(cfg.private_read_only_dirs[0].audience, Audience::Local);
    }

    #[test]
    fn private_read_only_dirs_parse_alias_path_pairs() {
        let raw: RawConfig = serde_yaml::from_str(
            "privateReadOnlyDirs:\n  - alias: notes\n    path: /Users/x/Notes\n  - alias: journal\n    path: /Users/x/Journal\n",
        )
        .unwrap();
        let cfg = Config::from_raw(raw);
        let dirs = &cfg.private_read_only_dirs;
        assert_eq!(dirs.len(), 2);
        assert_eq!(dirs[0].alias, "notes");
        assert_eq!(dirs[0].path, std::path::PathBuf::from("/Users/x/Notes"));
        assert_eq!(dirs[1].alias, "journal");
    }

    #[test]
    fn private_read_only_dirs_parse_exclude_dirs() {
        let raw: RawConfig = serde_yaml::from_str(
            "privateReadOnlyDirs:\n  - alias: obsidian\n    path: /Users/x/Notes\n    excludeDirs: [PromptBox, archive]\n",
        )
        .unwrap();
        let cfg = Config::from_raw(raw);
        let d = &cfg.private_read_only_dirs[0];
        assert_eq!(d.alias, "obsidian");
        assert_eq!(d.exclude_dirs, vec!["PromptBox", "archive"]);
    }

    #[test]
    fn compaction_camelcase_trigger_tokens() {
        let cfg = Config::from_raw(
            serde_yaml::from_str("compaction:\n  enabled: true\n  triggerTokens: 123000\n").unwrap(),
        );
        assert!(cfg.compaction.enabled);
        assert_eq!(cfg.compaction.trigger_tokens, 123000);
    }

    #[test]
    fn task_execution_overrides_parse_from_camelcase_config() {
        let raw = parse_raw_config(
            "version: 2\nproviders: []\ntaskExecution:\n  maxIterations: 45\n  maxWebSearches: 14\n  maxSubagents: 8\n  maxOutputTokens: 20000\n",
        )
        .unwrap();
        let cfg = Config::from_raw(raw);
        assert_eq!(cfg.task_execution.max_iterations, Some(45));
        assert_eq!(cfg.task_execution.max_web_searches, Some(14));
        // `maxSubagents` went with spawn_subagent; a config that still sets it
        // must keep loading.
        assert_eq!(cfg.task_execution.max_output_tokens, Some(20_000));
    }
}

/// Stage a complete, private file on the same filesystem before publishing it.
fn stage_config(path: &Path, text: &str) -> std::io::Result<tempfile::NamedTempFile> {
    use std::io::Write;
    let mut staged = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    staged.write_all(text.as_bytes())?;
    staged.as_file().sync_all()?;
    Ok(staged)
}

pub(crate) fn validate_config(text: &str) -> Result<RawConfig, crate::error::AppError> {
    parse_raw_config(text).map_err(|error| {
        // A serde type error can echo the invalid value, including a credential.
        let detail = match error.downcast_ref::<serde_yaml::Error>() {
            Some(yaml) => yaml
                .location()
                .map(|p| format!(" at line {}, column {}", p.line(), p.column()))
                .unwrap_or_default(),
            None => format!(": {error}"),
        };
        crate::error::AppError::BadRequest(format!(
            "Invalid config.yaml{detail}. Check the file and retry."
        ))
    })
}

pub(crate) fn create_config(path: &Path, text: &str) -> Result<(), crate::error::AppError> {
    validate_config(text)?;
    stage_config(path, text)?
        .persist_noclobber(path)
        .map_err(|e| {
            if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                crate::error::AppError::Conflict(
                    "config.yaml already exists. Reopen your vault to load it.".into(),
                )
            } else {
                e.error.into()
            }
        })?;
    Ok(())
}

/// Serialize Alloy writers across the desktop and standalone processes on the same host.
/// The lock is outside the synced vault and remains stable across atomic replacements.
pub(crate) fn update_config(
    path: &Path,
    edit: impl FnOnce(&str) -> String,
) -> Result<(), crate::error::AppError> {
    use std::fs;
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("Missing config directory"))?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(crate::vault::local_lock_path(parent, "config"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    // Follow an existing config symlink when replacing its target.
    let target = path.canonicalize()?;
    let existing = fs::read_to_string(&target)?;
    validate_config(&existing)?;
    let next = edit(&existing);
    if next == existing {
        return Ok(());
    }
    validate_config(&next)?;
    let permissions = fs::metadata(&target)?.permissions();
    if permissions.readonly() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "config.yaml is read-only",
        )
        .into());
    }
    let staged = stage_config(&target, &next)?;
    staged.as_file().set_permissions(permissions)?;
    // An editor or sync client can change the file independently of our lock.
    if path.canonicalize()? != target || fs::read_to_string(&target)? != existing {
        return Err(crate::error::AppError::Conflict(
            "config.yaml changed during the save. Reload and try again.".into(),
        ));
    }
    staged.persist(&target).map_err(|e| e.error)?;
    Ok(())
}

/// Replace a top-level `key: value` line, preserving every other line; append
/// the key if absent.
pub(crate) fn splice_scalar(existing: &str, key: &str, value: &str) -> String {
    let line = format!("{key}: {value}");
    if existing.trim().is_empty() {
        return format!("{line}\n");
    }
    let prefix = format!("{key}:");
    let mut lines: Vec<String> = existing.split('\n').map(String::from).collect();
    for l in lines.iter_mut() {
        if l.starts_with(&prefix) {
            *l = line.clone();
            return lines.join("\n");
        }
    }
    let sep = if existing.ends_with('\n') { "" } else { "\n" };
    format!("{existing}{sep}{line}\n")
}

/// Remove a top-level `key: value` line, preserving every other line.
pub(crate) fn remove_scalar(existing: &str, key: &str) -> String {
    let prefix = format!("{key}:");
    existing
        .split('\n')
        .filter(|line| !line.starts_with(&prefix))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn write_share_on_network(path: &Path, enabled: bool) -> anyhow::Result<()> {
    Ok(update_config(path, |text| {
        splice_scalar(
            text,
            "shareOnNetwork",
            if enabled { "true" } else { "false" },
        )
    })?)
}
