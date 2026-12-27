import { describe, it, expect, afterEach, vi, onTestFinished } from 'vitest';
import { generateMessageId, newConversationId } from './ids';

describe('generateMessageId', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('returns msg- followed by 4 hex chars', () => {
    // 0.9 has a long, repeating base-16 fraction, so slice(2, 6) yields a full
    // 4-char group — letting us assert the exact documented pattern.
    vi.spyOn(Math, 'random').mockReturnValue(0.9);
    expect(generateMessageId()).toMatch(/^msg-[0-9a-f]{4}$/);
  });

  it('always starts with "msg-" and uses only hex chars', () => {
    // Real Math.random can occasionally produce a short fraction (e.g. 0.5 ->
    // "0.8"), so the group is 1–4 hex chars in the wild; the prefix and charset
    // are the invariant.
    for (let i = 0; i < 1000; i++) {
      expect(generateMessageId()).toMatch(/^msg-[0-9a-f]{1,4}$/);
    }
  });

  it('produces varied ids across calls', () => {
    const ids = new Set(Array.from({ length: 50 }, () => generateMessageId()));
    expect(ids.size).toBeGreaterThan(1);
  });
});

describe('newConversationId', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('uses the local date with the local time, even when UTC is already tomorrow', () => {
    vi.spyOn(Math, 'random').mockReturnValue(0.9);
    // Node reads TZ again when it changes, so this holds on a UTC CI machine too.
    const zone = process.env.TZ;
    process.env.TZ = 'America/Los_Angeles';
    onTestFinished(() => {
      if (zone === undefined) delete process.env.TZ;
      else process.env.TZ = zone;
    });
    // 8:05 pm on Dec 26 in Seattle is already Dec 27 in UTC, which the old id
    // took its date from.
    const evening = new Date(2026, 11, 26, 20, 5);
    expect(newConversationId(evening)).toMatch(/^2026-12-26-2005-[0-9a-f]{4}$/);
  });
});
