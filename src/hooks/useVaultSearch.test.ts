import { act, renderHook, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { searchVault, type VaultSearchHit } from '../services/vaultSearch';
import { SLOW_SEARCH_MS, useVaultSearch, vaultSearchHitKey } from './useVaultSearch';

vi.mock('../services/vaultSearch', () => ({ searchVault: vi.fn() }));

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const hit = (id: string, snippet: string): VaultSearchHit => ({
  type: 'conversation',
  id,
  title: id,
  snippet,
});

beforeEach(() => {
  vi.mocked(searchVault).mockReset();
});

afterEach(() => {
  vi.useRealTimers();
});

describe('useVaultSearch', () => {
  it('does not request one-character queries', () => {
    const { result } = renderHook(() => useVaultSearch('x'));
    expect(searchVault).not.toHaveBeenCalled();
    expect(result.current.matches.size).toBe(0);
    expect(result.current.loading).toBe(false);
  });

  it('keeps snippets and distinguishes timeline item types', async () => {
    vi.mocked(searchVault).mockResolvedValue([
      hit('shared-id', 'conversation context'),
      { type: 'note', id: 'shared-id', title: 'Note', snippet: 'note context' },
    ]);

    const { result } = renderHook(() => useVaultSearch('context'));
    await waitFor(() => expect(result.current.query).toBe('context'));

    expect(result.current.matches.get(vaultSearchHitKey('conversation', 'shared-id'))?.snippet)
      .toBe('conversation context');
    expect(result.current.matches.get(vaultSearchHitKey('note', 'shared-id'))?.snippet)
      .toBe('note context');
  });

  it('holds the previous results until the new ones arrive, ignoring stale responses', async () => {
    const beta = deferred<VaultSearchHit[]>();
    const gamma = deferred<VaultSearchHit[]>();
    vi.mocked(searchVault)
      .mockResolvedValueOnce([hit('alpha', 'old result')])
      .mockReturnValueOnce(beta.promise)
      .mockReturnValueOnce(gamma.promise);

    const { result, rerender } = renderHook(
      ({ query }) => useVaultSearch(query),
      { initialProps: { query: 'alpha' } },
    );
    await waitFor(() => expect(result.current.matches.has('conversation:alpha')).toBe(true));

    rerender({ query: 'beta' });
    expect(result.current.query).toBe('alpha');
    expect(result.current.matches.has('conversation:alpha')).toBe(true);

    // Move on again while beta's request is still running.
    rerender({ query: 'gamma' });
    act(() => gamma.resolve([hit('gamma', 'new result')]));
    await waitFor(() => expect(result.current.matches.has('conversation:gamma')).toBe(true));

    // A fetch implementation may resolve despite abort. It still must not
    // overwrite the result associated with the current query.
    await act(async () => beta.resolve([hit('beta-late', 'stale result')]));
    expect(result.current.query).toBe('gamma');
    expect(result.current.matches.has('conversation:gamma')).toBe(true);
    expect(result.current.matches.has('conversation:beta-late')).toBe(false);
  });

  it('drops results at once when cleared, and does not bring them back for the next query', async () => {
    vi.mocked(searchVault)
      .mockResolvedValueOnce([hit('alpha', 'old result')])
      .mockReturnValueOnce(new Promise(() => {}));
    const { result, rerender } = renderHook(
      ({ query }) => useVaultSearch(query),
      { initialProps: { query: 'alpha' } },
    );
    await waitFor(() => expect(result.current.query).toBe('alpha'));

    rerender({ query: '' });
    expect(result.current).toMatchObject({ query: '', loading: false });
    expect(result.current.matches.size).toBe(0);

    rerender({ query: 'beta' });
    expect(result.current.query).toBe('');
    expect(result.current.matches.size).toBe(0);
  });

  it('falls back to local matching when the search is slow, then adds its results', async () => {
    vi.useFakeTimers();
    const slow = deferred<VaultSearchHit[]>();
    vi.mocked(searchVault).mockReturnValueOnce(slow.promise);
    const { result } = renderHook(() => useVaultSearch('slow'));

    act(() => vi.advanceTimersByTime(SLOW_SEARCH_MS - 1));
    expect(result.current.query).toBe('');
    act(() => vi.advanceTimersByTime(1));
    expect(result.current).toMatchObject({ query: 'slow', loading: true });

    await act(async () => slow.resolve([hit('found', 'late but current')]));
    expect(result.current.loading).toBe(false);
    expect(result.current.matches.has('conversation:found')).toBe(true);
  });

  it('falls back to local matching when the search fails', async () => {
    vi.mocked(searchVault)
      .mockResolvedValueOnce([hit('alpha', 'old result')])
      .mockRejectedValueOnce(new Error('HTTP 500'));
    const { result, rerender } = renderHook(
      ({ query }) => useVaultSearch(query),
      { initialProps: { query: 'alpha' } },
    );
    await waitFor(() => expect(result.current.query).toBe('alpha'));

    rerender({ query: 'beta' });
    await waitFor(() => expect(result.current.query).toBe('beta'));
    expect(result.current.matches.size).toBe(0);
    expect(result.current.loading).toBe(false);
    expect(result.current.error?.message).toBe('HTTP 500');
  });
});
