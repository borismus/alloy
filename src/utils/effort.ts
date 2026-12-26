import type { ModelInfo } from '../types';

/**
 * Effort levels as providers name them ("low", "xhigh"), lowest first in each
 * model's `efforts`. A model with efforts but no `defaultEffort` is Auto when
 * none is chosen: Alloy sends nothing and the provider decides.
 */

const LABELS: Record<string, string> = { xhigh: 'XHigh' };

/** "xhigh" → "XHigh", "low" → "Low". */
export function effortLabel(effort: string): string {
  return LABELS[effort] ?? effort.charAt(0).toUpperCase() + effort.slice(1);
}

/**
 * The model and effort a saved key stands for. Antigravity once listed each
 * effort as a model of its own (`agy-cli/gemini-4-neon-xhigh`); such a key is
 * its family at that effort. Any other key is itself, with no effort.
 */
export function resolveModelChoice(key: string, models: ModelInfo[]): { key: string; effort?: string } {
  if (!key || models.some(m => m.key === key)) return { key };
  for (const model of models) {
    const effort = key.startsWith(`${model.key}-`) ? key.slice(model.key.length + 1) : '';
    if (effort && model.efforts?.includes(effort)) return { key: model.key, effort };
  }
  return { key };
}

/** The effort a turn will run at: the chosen one when the model has it, else its default. */
export function effectiveEffort(model: ModelInfo | undefined, effort: string | undefined): string | undefined {
  if (!model?.efforts?.length) return undefined;
  return effort && model.efforts.includes(effort) ? effort : model.defaultEffort;
}

/** Switching models keeps the effort when the new model has it, else its default (unset). */
export function effortAfterSwitch(effort: string | undefined, model: ModelInfo | undefined): string | undefined {
  return effort && model?.efforts?.includes(effort) ? effort : undefined;
}

/** A copy carrying `effort`, or no effort key at all when unset. */
export function withEffort<T extends { effort?: string }>(item: T, effort: string | undefined): T {
  const next = { ...item, effort };
  if (!effort) delete next.effort;
  return next;
}
