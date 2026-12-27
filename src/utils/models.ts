import { ProviderType, ModelInfo } from '../types';
import { effortAfterSwitch } from './effort';

export const PROVIDER_NAMES: Record<ProviderType, string> = {
  anthropic: 'Anthropic',
  openai: 'OpenAI',
  gemini: 'Gemini',
  grok: 'Grok',
  openrouter: 'OpenRouter',
  'claude-cli': 'Anthropic Claude (subscription)',
  'codex-cli': 'OpenAI Codex (subscription)',
  'agy-cli': 'Google Antigravity (subscription)',
  mlx: 'oMLX',
};

/**
 * Short uppercase tag shown as a chip in the model picker (e.g. "OR", "MLX",
 * "ANT"). Compact provenance that doesn't crowd the model name; the full
 * provider name lives in the chip's tooltip via {@link providerLabel}.
 */
export const PROVIDER_TAGS: Record<ProviderType, string> = {
  anthropic: 'ANT',
  openai: 'OAI',
  gemini: 'GEM',
  grok: 'GROK',
  openrouter: 'OR',
  'claude-cli': 'ANT',
  'codex-cli': 'OAI',
  'agy-cli': 'AGY',
  mlx: 'MLX',
};

/**
 * Human-readable provider label for a model. Prefers the backend-supplied
 * provider id, falling back to the model key's prefix. Unknown ids (arbitrary
 * `providers:` entries in config.yaml) are prettified rather than dropped, so
 * the picker never shows a blank provider.
 */
export function providerLabel(providerId: string | undefined, modelKey: string): string {
  const id = providerId || modelKey.split('/')[0] || '';
  const known = PROVIDER_NAMES[id as ProviderType];
  if (known) return known;
  // User-defined oMLX endpoints (`mlx-local`, `omlx-m4`, …) should read — and
  // therefore SEARCH — as oMLX rather than as a prettified raw id.
  if (id.toLowerCase().includes('mlx')) return `oMLX (${id})`;
  return id.charAt(0).toUpperCase() + id.slice(1);
}

/**
 * Short provider tag for the picker chip. Known providers use a curated tag;
 * unknown ids fall back to their first three characters uppercased.
 */
export function providerTag(providerId: string | undefined, modelKey: string): string {
  const id = providerId || modelKey.split('/')[0] || '';
  return PROVIDER_TAGS[id as ProviderType] || id.slice(0, 3).toUpperCase();
}

/**
 * The name to show for a model anywhere in the UI. Prefers the catalog's
 * display name; a key whose provider prefix differs from the catalog's (an
 * older conversation saved under another provider) still resolves by its model
 * id. Unknown models fall back to the bare id without the provider prefix.
 */
export function modelDisplayName(modelKey: string, availableModels: ModelInfo[]): string {
  const exact = availableModels.find(m => m.key === modelKey);
  if (exact) return exact.name;
  const slash = modelKey.indexOf('/');
  const id = slash === -1 ? modelKey : modelKey.slice(slash + 1);
  const sameId = availableModels.find(m => m.key.slice(m.key.indexOf('/') + 1) === id);
  return sameId ? sameId.name : humanizeModelId(id);
}

/**
 * Turn a model id like "gemini-3.1-pro-preview" into "Gemini 3.1 Pro Preview"
 * when the catalog doesn't know the model (renamed, deprecated, host offline),
 * so it still reads like the names around it.
 */
function humanizeModelId(id: string): string {
  const tail = id.split('/').pop() ?? id;
  return tail
    .split(/[-_]+/)
    .filter(Boolean)
    .map(part => (/^\d/.test(part) ? part : part.charAt(0).toUpperCase() + part.slice(1)))
    .join(' ');
}

/** A configured provider and whether the backend trusts it as local. */
export interface ProviderLocality {
  id: string;
  local: boolean;
}

/**
 * Whether a model runs locally (on-device / trusted hardware), for the privacy
 * badge and warnings. Decided from config via the backend (`/api/providers`),
 * never from discovery: whether the model's host is reachable right now has no
 * bearing on whether it is local. Resolves the provider the way the backend
 * does: a `provider/` prefix naming a configured provider, else the default
 * (first) provider. Only while the provider list hasn't loaded does it fall
 * back to the discovered catalog's flag.
 */
export function isLocalModel(
  modelKey: string,
  providers: ProviderLocality[],
  availableModels: ModelInfo[] = [],
): boolean {
  if (providers.length === 0) {
    return availableModels.some(m => m.key === modelKey && m.local);
  }
  const prefix = modelKey.split('/')[0];
  const provider = providers.find(p => p.id === prefix) ?? providers[0];
  return provider.local;
}

/**
 * Choose the model for a newly created resource. While discovery is still in
 * flight, trust config.yaml; once the catalog is available, only return a key
 * the picker can render.
 */
export function chooseDefaultModel(
  configuredDefault: string | undefined,
  favoriteModels: string[] | undefined,
  availableModels: ModelInfo[],
): string | null {
  if (availableModels.length === 0) {
    // Discovery is asynchronous. Honor the configured default before the live
    // catalog arrives; if it is blank, preserve config order as the fallback.
    return configuredDefault || favoriteModels?.[0] || null;
  }

  const validKeys = new Set(availableModels.map(model => model.key));
  if (configuredDefault && validKeys.has(configuredDefault)) {
    return configuredDefault;
  }

  // A stale/offline default cannot be rendered by the picker. Fall back in a
  // stable order: first reachable configured favorite, then catalog order.
  return (favoriteModels ?? []).find(key => validKeys.has(key))
    ?? availableModels[0]?.key
    ?? null;
}


/**
 * The model and effort a new conversation starts with. The saved effort goes
 * only with the saved default model, not with a fallback for it, and only when
 * the model takes that level. Before discovery it's trusted, like the model;
 * the server checks it again on every turn.
 */
export function chooseDefaultChoice(
  config: { defaultModel?: string; defaultEffort?: string; favoriteModels?: string[] } | null | undefined,
  availableModels: ModelInfo[],
): { model: string; effort?: string } | null {
  const model = chooseDefaultModel(config?.defaultModel, config?.favoriteModels, availableModels);
  if (!model) return null;
  if (model !== config?.defaultModel || !config.defaultEffort) return { model };
  const effort = availableModels.length === 0
    ? config.defaultEffort
    : effortAfterSwitch(config.defaultEffort, availableModels.find(m => m.key === model));
  return effort ? { model, effort } : { model };
}
