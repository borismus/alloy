import { useEffect, useMemo, useSyncExternalStore } from 'react';
import type { Pluggable } from 'unified';

/**
 * Code highlighting and math, loaded on first use. Together they were about a
 * quarter of the startup bundle, and most messages have neither, so a message
 * that needs one asks for it and re-renders once it's here. Both also load
 * when the app is idle, so that wait is rare.
 */
type Kind = 'highlight' | 'math';

const loaders: Record<Kind, () => Promise<Pluggable>> = {
  highlight: () => import('rehype-highlight').then(m => m.default),
  math: () => import('./katexPlugin').then(m => m.default),
};
const loaded: Partial<Record<Kind, Pluggable>> = {};
const loading: Partial<Record<Kind, Promise<void>>> = {};
const listeners = new Set<() => void>();
let version = 0;

function load(kind: Kind): Promise<void> {
  if (loaded[kind]) return Promise.resolve();
  loading[kind] ??= loaders[kind]()
    .then(plugin => {
      loaded[kind] = plugin;
      version++;
      listeners.forEach(listener => listener());
    })
    .catch(error => {
      // Leave it to the next message to try again (a dropped connection, say).
      delete loading[kind];
      console.warn(`[markdown] couldn't load ${kind}:`, error);
    });
  return loading[kind]!;
}

/** Load both now, as on an idle app. Resolves when they're in. */
export function preloadMarkdownPlugins(): Promise<void> {
  return Promise.all([load('highlight'), load('math')]).then(() => undefined);
}

let idleScheduled = false;
function preloadWhenIdle() {
  if (idleScheduled) return;
  idleScheduled = true;
  const start = () => void preloadMarkdownPlugins();
  if (typeof window.requestIdleCallback === 'function') window.requestIdleCallback(start, { timeout: 10_000 });
  else window.setTimeout(start, 3_000);
}

/** A fenced code block: rehype-highlight only colors blocks that name a language. */
export const needsHighlight = (markdown: string) => /(^|\n)[ \t]*(```|~~~)/.test(markdown);
/** remark-math reads `$…$` and `$$…$$`; other delimiters are rewritten to them first. */
export const needsMath = (markdown: string) => markdown.includes('$');

const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => listeners.delete(listener);
};

/** The rehype plugins `markdown` needs, among those loaded so far. */
export function useRehypePlugins(markdown: string): Pluggable[] {
  const highlight = needsHighlight(markdown);
  const math = needsMath(markdown);
  const current = useSyncExternalStore(subscribe, () => version);
  useEffect(() => {
    if (highlight) void load('highlight');
    if (math) void load('math');
    preloadWhenIdle();
  }, [highlight, math]);
  return useMemo(() => {
    void current;
    const plugins: Pluggable[] = [];
    // The same order as before: highlighting, then math.
    if (highlight && loaded.highlight) plugins.push(loaded.highlight);
    if (math && loaded.math) plugins.push(loaded.math);
    return plugins;
  }, [highlight, math, current]);
}
