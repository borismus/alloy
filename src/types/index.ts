// Core types for Alloy

export type ProviderType = 'anthropic' | 'openai' | 'gemini' | 'grok' | 'openrouter' | 'claude-cli' | 'codex-cli' | 'agy-cli' | 'mlx';

/** Minimal conversation reference for wiki-link title lookups */
export interface ConversationInfo {
  id: string;
  title?: string;
}

// Helper functions for unified model format: "provider/model-id"
export function parseModelId(modelString: string): { provider: ProviderType; modelId: string } {
  const [provider, ...rest] = modelString.split('/');
  return {
    provider: provider as ProviderType,
    modelId: rest.join('/'),  // Handle model IDs that might contain '/'
  };
}

export function formatModelId(provider: ProviderType, modelId: string): string {
  return `${provider}/${modelId}`;
}

export function getProviderFromModel(modelString: string): ProviderType {
  return parseModelId(modelString).provider;
}

export function getModelIdFromModel(modelString: string): string {
  return parseModelId(modelString).modelId;
}

export interface Attachment {
  type: 'image' | 'file';
  path: string;          // Relative path: attachments/{convId}-img-001.png or {convId}-file-001.pdf
  mimeType: string;      // image/png, image/jpeg, image/webp, application/pdf, or a text type (inlined)
  name?: string;         // Original filename (files only)
}

export interface ToolUse {
  type: string;           // tool name: 'read_file', 'web_fetch', etc.
  input?: Record<string, unknown>;  // tool inputs (for debugging)
  result?: string;        // truncated result (for display)
  isError?: boolean;
  /** User's decision on a proposed memory.md or skill change, or thread (see ProposalCard). */
  proposal?: 'accepted' | 'rejected';
}

export interface SkillUse {
  name: string;           // skill name: 'critique-writing', 'web-search', etc.
  description?: string;   // skill description for display
}

// Token usage and cost tracking for an API response
export interface Usage {
  inputTokens: number;              // Uncached input tokens (billed at full rate)
  outputTokens: number;
  cachedInputTokens?: number;       // Tokens read from prompt cache (billed at ~10% rate, Anthropic)
  cacheCreationInputTokens?: number; // Tokens written to prompt cache (billed at ~125% rate, Anthropic)
  cost?: number;        // Estimated USD (omitted for free/unknown models)
  responseId?: string;  // Provider response ID for billing cross-reference
  durationMs?: number;  // Wall-clock time to produce the response (model + tool loop)
  connectionRetries?: number; // Pre-response connection failures recovered during task execution
}

// Sub-agent response stored on completed messages
export interface SubagentResponse {
  name: string;           // Short label (e.g., "Research", "Analysis")
  model: string;          // Format: "provider/model-id"
  prompt?: string;        // The prompt given to the sub-agent
  content: string;
  toolUse?: ToolUse[];
  skillUse?: SkillUse[];
  usage?: Usage;
}

// Sub-agent streaming state during execution
export interface SubagentStreamingState {
  name: string;
  model: string;
  prompt?: string;
  content: string;
  status: 'pending' | 'streaming' | 'complete' | 'error';
  error?: string;
  toolUse?: ToolUse[];
}

// An attachment picked in the composer but not yet saved to the vault.
export interface PendingAttachment {
  data: Uint8Array;
  mimeType: string;
  name: string;
  preview?: string;  // Object URL for image thumbnails; absent for files
}

export interface QueuedMessage {
  id: string;
  content: string;
  pendingAttachments: PendingAttachment[];
}

export interface Message {
  // Unique identifier for provenance tracking (e.g., 'msg-a1b2')
  id?: string;
  // 'log' messages are for UI display only and are filtered out before sending to agents.
  // 'compacted' messages are server-generated summaries of older turns: they are kept in
  // history and rendered as a card, but at send time the server transmits only the most
  // recent compacted message (as context) plus everything after it. See alloy-server/src/compaction.rs.
  role: 'user' | 'assistant' | 'log' | 'compacted';
  timestamp: string;
  content: string;
  /** Kind of device a user message was sent from, for usage stats. */
  client?: 'mobile' | 'desktop';
  /** Persisted backend failure for an assistant turn. May accompany partial content/tools. */
  error?: string;
  failureKind?: 'provider_login_required';
  /**
   * Provider-supplied reasoning streamed before the turn failed or was stopped,
   * kept for the record. Only those turns carry it, and it is never sent back
   * to a model.
   */
  partialReasoning?: string;
  /**
   * Stable code set by the backend when the turn answered but had to stop short
   * of finishing its work (currently only `context_budget`). Distinct from
   * `error`: the content is a real answer, just built on partial evidence.
   */
  incompleteReason?: string;
  // Which model generated this assistant response
  // Format: "provider/model-id" (e.g., "anthropic/claude-sonnet-4-5-20250929")
  model?: string;
  // Attachments (images, etc.)
  attachments?: Attachment[];
  // Tools used in this message (e.g., web search)
  toolUse?: ToolUse[];
  // Skills applied in this message
  skillUse?: SkillUse[];
  // Sub-agent responses spawned during this message
  subagentResponses?: SubagentResponse[];
  // Token usage and cost for this response
  usage?: Usage;
}

export interface ModelInfo {
  key: string;   // Format: "provider/model-id" (e.g., "anthropic/claude-sonnet-4-5-20250929")
  name: string;  // Human-readable display name (e.g., "Sonnet 4.5")
  contextWindow?: number; // Max input tokens (e.g., 200000 for Claude, 1000000 for Gemini)
  contextWindowSource?: 'context_length' | 'max_model_len' | 'max_context_length' | 'context_window' | 'model_alias' | 'assumed';
  provider?: string;      // Provider id (e.g., "mlx", "openrouter") for unambiguous labeling
  local?: boolean;        // True when served from this machine (loopback) — prompts stay on-device
  // False only for providers that cannot accept images at all (e.g. codex exec,
  // which takes a single text prompt). Absent means supported — the backend
  // omits it when true, so don't test truthiness, test `=== false`.
  supportsImages?: boolean;
  // True only when the model reads PDFs natively (Claude CLI, OpenRouter).
  // Unlike images, absent means unsupported — Alloy never extracts PDF text.
  supportsPdfs?: boolean;
  // Largest PDF the provider is known to deliver, when it drops larger ones
  // silently (the Claude CLI). Absent means no known limit.
  maxPdfBytes?: number;
  // Effort levels the model takes, lowest first, as its provider names them
  // ("low", "xhigh"). Absent when it has no effort setting.
  efforts?: string[];
  // The level used when none is chosen. Absent with efforts means Auto: no
  // effort is sent and the provider decides. See utils/effort.ts.
  defaultEffort?: string;
}

export interface TaskSchedule {
  cron: string;
  timezone: string;
}

export interface TaskTrigger {
  condition: string;
}

/**
 * Per-task limit overrides. Resolved by the Rust executor over the global
 * `taskExecution` config and the built-in task defaults, then clamped. Edited
 * in the task YAML; the SPA only carries it so edits round-trip.
 */
export interface TaskExecutionOverrides {
  maxIterations?: number;
  maxWebSearches?: number;
  maxOutputTokens?: number;
}

export interface TaskAttempt {
  failureKind?: 'provider_login_required';
  timestamp: string;
  result: 'completed' | 'triggered' | 'skipped' | 'error';
  reasoning: string;
  runner?: string;
  error?: string;
  usage?: Usage;
  /** Thinking the model streamed before a failed run; only the newest attempt keeps it. */
  partialReasoning?: string;
}

/** Marks a run in progress; the server refreshes `heartbeatAt` while it runs. */
export interface TaskRun {
  host: string;
  startedAt: string;
  heartbeatAt: string;
}

// Scheduled task stored in tasks/. `trigger` is the optional delivery gate:
// without it every successful run is delivered; with it the result is surfaced
// only when the condition is met.
export interface ScheduledTask {
  id: string;
  created: string;
  updated: string;
  title: string;
  model: string;
  /** The effort level chosen for the task's model; unset uses its default. */
  effort?: string;
  enabled: boolean;
  /** When true, delivered results and failure alerts (1st, 3rd, 7th failure in a row) are emailed via services.email (Resend). */
  email?: boolean;
  prompt: string;
  schedule: TaskSchedule;
  trigger?: TaskTrigger;
  /** Optional limit overrides for this task's unattended runs. */
  execution?: TaskExecutionOverrides;
  lastScheduledAt?: string;
  lastRunAt?: string;
  lastDeliveredAt?: string;
  history?: TaskAttempt[];
  running?: TaskRun;
  messages: Message[];
  /** Set on a task from the task list, which carries only its newest
   *  delivered result; its page loads the whole file (`loadTask`). */
  messagesTrimmed?: boolean;
}

export interface Conversation {
  id: string;
  created: string;
  updated: string;
  model: string;  // Format: "provider/model-id" (e.g., "anthropic/claude-sonnet-4-5-20250929")
  /** The effort level chosen for this conversation; unset uses the model's default. */
  effort?: string;
  title?: string;
  memory_version?: number;
  /**
   * Set by the backend when a turn in this conversation read local-only
   * material (a `private/` mount, or another conversation already marked).
   * Cloud models cannot read such a conversation from the vault, and switching
   * this conversation to a cloud model warns first. Never cleared once set.
   */
  private?: boolean;
  /**
   * Set on a background thread a model started with `spawn_thread` (see
   * alloy-server/src/threads.rs): the conversation that started it, how it
   * stands, and the machine running it.
   */
  parentId?: string;
  threadStatus?: 'running' | 'done' | 'failed';
  threadHost?: string;
  /** Set on a workspace thread: a coding agent in a VM (alloy-server/src/workspace). */
  workspace?: { agent: string; repo?: string };
  messages: Message[];
  // ISO timestamp of the most recent compaction (auto or manual). Omitted if never compacted.
  lastCompactedAt?: string;
  // False for list summaries loaded metadata-only (messages: []) at startup;
  // true/undefined once the full conversation has been loaded. Drives lazy
  // loading of message bodies on open. See vaultService.loadConversationSummaries.
  messagesLoaded?: boolean;
}

export interface ProviderConfig {
  id: string;
  kind: 'openai_compatible' | 'cli';
  /** Required when kind is `cli`; omitted for HTTP providers. */
  adapter?: 'claude' | 'codex';
  baseUrl?: string;
  apiKey?: string;
  command?: string;
  oauthToken?: string;
  // Explicit trust boundary for an on-device / private-LAN endpoint whose
  // prompts never leave the user's network (padlock badge, private-dir access,
  // offline tolerance). Only `true` grants local status; false/omitted is cloud.
  // Valid only for openai_compatible; CLI adapters are always cloud.
  local?: boolean;
}

// Canonical config.yaml schema (v2). camelCase throughout; all model providers
// live under `providers:`. No legacy per-vendor API-key flat keys.
export interface Config {
  version?: number;
  defaultModel: string;  // Format: "provider/model-id" (e.g., "openrouter/anthropic/claude-opus-4-6")
  // The effort new work on defaultModel starts at; unset uses the model's own
  // default. Applies to no other model.
  defaultEffort?: string;
  // Independently favorited models shown beneath the fixed default in selectors.
  favoriteModels?: string[];
  // User-defined models, additive to the bundled defaults.
  // Entries whose key collides with a bundled model are ignored.
  models?: ModelInfo[];
  // Where the "Edit" actions open vault files. 'obsidian' opens markdown notes
  // via the obsidian:// URI; 'system' (and any non-markdown file) opens with the
  // OS default app. Defaults to 'obsidian' when unset.
  externalEditor?: 'obsidian' | 'system';
  // All model providers: OpenRouter (cloud), oMLX (local), Claude subscription (CLI).
  providers?: ProviderConfig[];
  shareOnNetwork?: boolean;
  sharePort?: number;
  /** Hostname assigned to automatic cron execution for this synced vault. */
  scheduledTaskRunner?: string;
  /** Runtime identity of the Alloy server serving this UI. */
  currentHost?: string;
  schedulerActive?: boolean;
  /**
   * Resolved auto-compaction settings. `triggerTokens` is the size at which the
   * server starts folding older turns into a summary — the limit a conversation
   * actually meets, typically far below the model's context window.
   */
  compaction?: { enabled: boolean; triggerTokens: number };
  serperApiKey?: string;
  sonioxApiKey?: string;
}

// Per-conversation streaming state
export interface ConversationStreamingState {
  isStreaming: boolean;
  streamingContent: string;
  /** Provider-supplied reasoning for the active stream only; never persisted. */
  streamingThinking?: string;
  thinkingStartedAt?: number;
  thinkingElapsedMs?: number;
  thinkingDurationMs?: number;
  streamingToolUse?: ToolUse[];
  error?: string;
  // Active sub-agents during streaming (keyed by agent ID)
  activeSubagents?: Map<string, SubagentStreamingState>;
  // Parent text from before sub-agents were spawned (streamingContent is reset for synthesis)
  preSubagentContent?: string;
}

// Timeline filter type (replaces old SidebarTab)
export type TimelineFilter = 'all' | 'conversations' | 'notes' | 'tasks' | 'skills' | 'outputs';

/** A VM thread's results: its folder under `outputs/` (see `GET /api/outputs`). */
export interface OutputInfo {
  folder: string;          // `outputs/<its thread's file stem>`
  files: string[];         // paths within it, sorted
  modified: number;        // when the newest file last changed, ms
}

// Note metadata for sidebar display
export interface NoteInfo {
  filename: string;        // e.g., "my-note.md"; memory.md and skills/<folder>/SKILL.md keep their vault path
  lastModified: number;    // Unix timestamp for sorting
  hasSkillContent: boolean; // true if contains &[[...]] markers
  content?: string;        // note body text, loaded for full-text search
}

// Unified timeline item for sidebar display
export interface TimelineItem {
  type: 'conversation' | 'note' | 'task' | 'output';
  id: string;              // conversation id, note filename, task id, or output folder
  title: string;           // display title
  lastUpdated: number;     // unix timestamp for sorting
  preview?: string;        // optional preview text
  // Type-specific data (one will be set based on type)
  conversation?: Conversation;
  note?: NoteInfo;
  task?: ScheduledTask;
  output?: OutputInfo;
  threadId?: string;       // an output's thread
}

// Selection state for main panel routing
export type SelectedItem =
  | { type: 'conversation'; id: string }
  | { type: 'note'; id: string }      // id = filename
  | { type: 'task'; id: string }
  | { type: 'output'; id: string; file?: string }  // id = its folder; file = the one shown
  | null;
