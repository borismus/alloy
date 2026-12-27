import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Message } from '../types';
import { executeViaServer, formatSentAt, reconnectToActiveSessions } from './server-streaming';

describe('formatSentAt', () => {
  it('formats a timestamp with weekday, date, and time', () => {
    const formatted = formatSentAt('2026-09-19T03:16:19.517Z');
    expect(formatted).toMatch(/2026/);
    expect(formatted).toMatch(/\d:\d{2}/);
  });

  it('is stable for the same message, so earlier turns stay cacheable', () => {
    expect(formatSentAt('2026-09-19T03:16:19.517Z')).toBe(formatSentAt('2026-09-19T03:16:19.517Z'));
  });

  it('passes through an unparseable timestamp rather than printing "Invalid Date"', () => {
    expect(formatSentAt('not a date')).toBe('not a date');
  });
});

describe('history sent with a turn', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("never includes what an earlier turn's tools read", async () => {
    // The local airlock: a private conversation runs on a local model, which
    // reads private notes with its tools, and is then switched to a cloud model.
    // The cloud model must receive only the visible conversation. Raw tool
    // results, sub-agent transcripts and reasoning stay in the vault file.
    const secret = 'JOURNAL-LINE-only-the-local-model-may-read';
    const messages: Message[] = [
      { id: 'u1', role: 'user', timestamp: '2026-10-01T10:00:00Z', content: 'What did I write about the trip?' },
      {
        id: 'a1',
        role: 'assistant',
        timestamp: '2026-10-01T10:00:05Z',
        content: 'You wrote that the trip was restful.',
        model: 'mlx/qwen',
        partialReasoning: `The journal says ${secret}`,
        toolUse: [{ type: 'read_file', input: { path: 'private/journal/trip.md' }, result: secret }],
        subagentResponses: [{
          name: 'Research',
          model: 'mlx/qwen',
          prompt: `Summarize ${secret}`,
          content: `Found ${secret}`,
          toolUse: [{ type: 'search_directory', result: secret }],
        }],
      },
      { id: 'u2', role: 'user', timestamp: '2026-10-01T10:01:00Z', content: 'Plan a similar trip.' },
    ];

    let body = '';
    vi.stubGlobal('fetch', vi.fn(async (_url: string, init?: RequestInit) => {
      body = String(init?.body ?? '');
      // Stop after the start request; the stream itself isn't under test.
      return { ok: false, status: 500, json: async () => ({ error: 'stop here' }) };
    }));

    await expect(executeViaServer(
      'conv-1', 'a2', 'codex-cli/gpt', messages, undefined, false, 'Plan a similar trip.',
    )).rejects.toThrow('stop here');

    const sent = JSON.parse(body).messages as Array<Record<string, unknown>>;
    expect(sent.map(m => m.content)).toEqual([
      'What did I write about the trip?',
      'You wrote that the trip was restful.',
      'Plan a similar trip.',
    ]);
    expect(body).not.toContain(secret);
  });
});

describe('attaching to a background thread', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('attaches only to the thread that appeared, and Stop stops its session', async () => {
    const fetchMock = vi.fn(async (url: string) => ({
      ok: true,
      json: async () => url.endsWith('/api/stream/active')
        ? [
            { sessionId: 'chat-1', conversationId: 'chat', status: 'streaming' },
            { sessionId: 'thread-t1', conversationId: 't1', status: 'streaming' },
          ]
        : {},
    }));
    const opened: string[] = [];
    class FakeEventSource {
      readyState = 1;
      onerror: (() => void) | null = null;
      constructor(url: string) { opened.push(url); }
      addEventListener() {}
      close() {}
    }
    vi.stubGlobal('fetch', fetchMock);
    vi.stubGlobal('EventSource', FakeEventSource);
    const controllers = new Map<string, AbortController>();
    const noop = () => {};

    await reconnectToActiveSessions({
      startStreaming: (id: string) => {
        const controller = new AbortController();
        controllers.set(id, controller);
        return controller;
      },
      updateStreamingContent: noop,
      setStreamingThinkingState: noop,
      updateStreamingThinking: noop,
      finishStreamingThinking: noop,
      completeStreaming: noop,
      stopStreaming: noop,
    }, 't1');

    expect([...controllers.keys()]).toEqual(['t1']);
    expect(opened).toHaveLength(1);
    expect(opened[0]).toContain('/api/stream/events/thread-t1');

    controllers.get('t1')!.abort();
    expect(fetchMock.mock.calls.map(([url]) => url)).toContainEqual(
      expect.stringContaining('/api/stream/stop/thread-t1'),
    );
  });

  it("follows the agent in a chat that became a VM thread, and leaves it running", async () => {
    // The chat's own finished turn is still listed, after the agent's.
    const fetchMock = vi.fn(async (url: string) => ({
      ok: true,
      json: async () => url.endsWith('/api/stream/active')
        ? [
            { sessionId: 'thread-chat', conversationId: 'chat', status: 'streaming' },
            { sessionId: 'chat-turn', conversationId: 'chat', status: 'complete' },
          ]
        : {},
    }));
    const opened: string[] = [];
    class FakeEventSource {
      readyState = 1;
      onerror: (() => void) | null = null;
      constructor(url: string) { opened.push(url); }
      addEventListener() {}
      close() {}
    }
    vi.stubGlobal('fetch', fetchMock);
    vi.stubGlobal('EventSource', FakeEventSource);
    const controllers = new Map<string, AbortController>();
    const noop = () => {};

    await reconnectToActiveSessions({
      // As the app's does: a new stream for a conversation aborts its last.
      startStreaming: (id: string) => {
        controllers.get(id)?.abort();
        const controller = new AbortController();
        controllers.set(id, controller);
        return controller;
      },
      updateStreamingContent: noop,
      setStreamingThinkingState: noop,
      updateStreamingThinking: noop,
      finishStreamingThinking: noop,
      completeStreaming: noop,
      stopStreaming: noop,
    }, 'chat');

    expect(opened).toEqual([expect.stringContaining('/api/stream/events/thread-chat')]);
    expect(fetchMock.mock.calls.map(([url]) => url)).not.toContainEqual(expect.stringContaining('/api/stream/stop/'));
  });
});
