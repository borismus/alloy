import { useEffect, useRef, useState } from 'react';
import { searchVault, type VaultSearchHit } from '../services/vaultSearch';

export type VaultSearchMatches = Map<string, VaultSearchHit>;

export function vaultSearchHitKey(type: VaultSearchHit['type'], id: string): string {
  return `${type}:${id}`;
}

interface SearchState {
  /** The query `matches` belongs to, and the one the list should show. */
  query: string;
  matches: VaultSearchMatches;
  /** True while `query` is shown with local matches only, the search still running. */
  loading: boolean;
  error: Error | null;
}

const EMPTY_MATCHES: VaultSearchMatches = new Map();

/**
 * How long a new query waits for the full search before the caller falls back
 * to local matches. Long enough that a normal vault scan answers first, so the
 * list changes once.
 */
export const SLOW_SEARCH_MS = 1000;

/**
 * Debounced queries are owned by the caller; this hook owns request lifetime.
 *
 * The returned `query` trails the input: it stays on the previous query, with
 * that query's matches, until the new one has its results. Filtering by it
 * makes the list go straight from one complete result set to the next, instead
 * of through a local-only one. If the search fails or takes longer than
 * SLOW_SEARCH_MS, `query` moves on without server matches.
 */
export function useVaultSearch(query: string): SearchState {
  const normalizedQuery = query.trim();
  const requestId = useRef(0);
  const [state, setState] = useState<SearchState>({
    query: '',
    matches: EMPTY_MATCHES,
    loading: false,
    error: null,
  });

  // Cleared, or too short to search for: nothing to wait for. Set during render
  // so the old results aren't drawn once more first.
  if (normalizedQuery.length < 2 && state.query !== normalizedQuery) {
    setState({ query: normalizedQuery, matches: EMPTY_MATCHES, loading: false, error: null });
  }

  useEffect(() => {
    const id = ++requestId.current;
    if (normalizedQuery.length < 2) return;

    const controller = new AbortController();
    const slowTimer = window.setTimeout(() => {
      setState(prev => (prev.query === normalizedQuery
        ? prev
        : { query: normalizedQuery, matches: EMPTY_MATCHES, loading: true, error: null }));
    }, SLOW_SEARCH_MS);

    searchVault(normalizedQuery, controller.signal)
      .then(hits => {
        if (requestId.current !== id) return;
        window.clearTimeout(slowTimer);
        const matches = new Map(
          hits.map(hit => [vaultSearchHitKey(hit.type, hit.id), hit]),
        );
        setState({ query: normalizedQuery, matches, loading: false, error: null });
      })
      .catch(error => {
        if (requestId.current !== id || (error as Error)?.name === 'AbortError') return;
        window.clearTimeout(slowTimer);
        setState({
          query: normalizedQuery,
          matches: EMPTY_MATCHES,
          loading: false,
          error: error instanceof Error ? error : new Error(String(error)),
        });
      });

    return () => {
      window.clearTimeout(slowTimer);
      controller.abort();
      // Also invalidate implementations that resolve despite abort, including
      // after this component unmounts.
      requestId.current = id + 1;
    };
  }, [normalizedQuery]);

  return state;
}
