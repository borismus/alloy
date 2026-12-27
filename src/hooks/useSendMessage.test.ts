import { act, renderHook } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { skillRegistry } from '../services/skills';
import { ServerStreamError } from '../services/server-streaming';
import { vaultService } from '../services/vault';
import type { Config, Conversation } from '../types';
import { sendingClient, useSendMessage } from './useSendMessage';

const serverMock = vi.hoisted(() => ({ execute: vi.fn() }));

vi.mock('../services/server-streaming', async () => {
  const actual = await vi.importActual<typeof import('../services/server-streaming')>(
    '../services/server-streaming',
  );
  return { ...actual, executeViaServer: serverMock.execute };
});

afterEach(() => {
  vi.restoreAllMocks();
  serverMock.execute.mockReset();
});

describe('useSendMessage server-owned errors', () => {
  it('does not overwrite an atomically persisted assistant error', async () => {
    const conversation: Conversation = {
      id: 'conv-error',
      model: 'mlx/test',
      created: '2024-01-01T10:00:00Z',
      updated: '2024-01-01T10:00:00Z',
      messages: [],
      messagesLoaded: true,
    };
    const persisted: Conversation = {
      ...conversation,
      messages: [
        {
          id: 'user-1',
          role: 'user',
          timestamp: '2024-01-01T10:01:00Z',
          content: 'research this',
        },
        {
          id: 'assistant-1',
          role: 'assistant',
          timestamp: '2024-01-01T10:02:00Z',
          content: '',
          error: 'model returned no final text',
          toolUse: [{ type: 'search_directory', result: 'no cost basis found' }],
        },
      ],
    };

    vi.spyOn(vaultService, 'getVaultPath').mockReturnValue(null);
    const save = vi.spyOn(vaultService, 'saveConversation').mockResolvedValue();
    let assistantMessageId = '';
    vi.spyOn(vaultService, 'loadConversation').mockImplementation(async () => ({
      ...persisted,
      messages: persisted.messages.map(message =>
        message.role === 'assistant' ? { ...message, id: assistantMessageId } : message
      ),
    }));
    vi.spyOn(skillRegistry, 'buildSystemPrompt').mockReturnValue('system');
    vi.spyOn(console, 'error').mockImplementation(() => {});
    serverMock.execute.mockImplementation(async (_conversationId, messageId) => {
      assistantMessageId = messageId;
      throw new ServerStreamError('model returned no final text', true);
    });

    const setDraftConversation = vi.fn();
    const setConversations = vi.fn();
    const { result } = renderHook(() => useSendMessage({
      config: {} as Config,
      memory: null,
      markSelfWrite: vi.fn(),
      showToast: vi.fn(),
      chatInterfaceRef: { current: { focusInput: vi.fn(), setInputText: vi.fn() } },
      setDraftConversation,
      setConversations,
      setStreamingThinkingState: vi.fn(),
      updateStreamingThinking: vi.fn(),
      finishStreamingThinking: vi.fn(),
      addToolUse: vi.fn(),
      startSubagents: vi.fn(),
      updateSubagentContent: vi.fn(),
      addSubagentToolUse: vi.fn(),
      completeSubagent: vi.fn(),
    }));

    await act(async () => {
      await result.current.handleSendMessage(conversation, 'research this', []);
    });

    // The initial user-message save remains client-owned. There must be no
    // second save after SSE reports a backend-persisted error.
    expect(save).toHaveBeenCalledTimes(1);
    // The saved user message records which kind of device sent it.
    expect(save.mock.calls[0][0].messages.at(-1)).toMatchObject({
      role: 'user',
      client: expect.stringMatching(/^(mobile|desktop)$/),
    });
    expect(vaultService.loadConversation).toHaveBeenCalledWith('conv-error');
    expect(setDraftConversation).toHaveBeenLastCalledWith(expect.any(Function));
    expect(setConversations).toHaveBeenLastCalledWith(expect.any(Function));
    const applyDraftUpdate = setDraftConversation.mock.lastCall?.[0];
    const displayed = applyDraftUpdate(persisted);
    expect(displayed.messages.at(-1)).toMatchObject({
      id: assistantMessageId,
      error: 'model returned no final text',
      toolUse: [{ type: 'search_directory' }],
    });
  });
});

describe('useSendMessage with a conversation whose messages are not read yet', () => {
  // The app holds a summary (no messages) while a resync re-reads a
  // conversation that changed on disk. A message sent then was saved as the
  // only one, and the conversation was retitled as if new.
  const summary: Conversation = {
    id: 'conv-long',
    title: 'Native Apple Watch recovery complications',
    model: 'agy-cli/neon',
    effort: 'high',
    created: '2026-12-27T17:24:26Z',
    updated: '2026-12-27T20:07:14Z',
    messages: [],
    messagesLoaded: false,
  };
  const onDisk: Conversation = {
    ...summary,
    effort: undefined,
    messagesLoaded: undefined,
    messages: [
      { id: 'u1', role: 'user', timestamp: '2026-12-27T17:24:26Z', content: 'Which recovery app?' },
      { id: 'a1', role: 'assistant', timestamp: '2026-12-27T17:25:00Z', content: 'Bevel or Athlytic.' },
    ],
  };

  function render() {
    const showToast = vi.fn();
    const setInputText = vi.fn();
    const { result } = renderHook(() => useSendMessage({
      config: {} as Config,
      memory: null,
      markSelfWrite: vi.fn(),
      showToast,
      chatInterfaceRef: { current: { focusInput: vi.fn(), setInputText } },
      setDraftConversation: vi.fn(),
      setConversations: vi.fn(),
      setStreamingThinkingState: vi.fn(),
      updateStreamingThinking: vi.fn(),
      finishStreamingThinking: vi.fn(),
      addToolUse: vi.fn(),
      startSubagents: vi.fn(),
      updateSubagentContent: vi.fn(),
      addSubagentToolUse: vi.fn(),
      completeSubagent: vi.fn(),
    }));
    return { send: result.current.handleSendMessage, showToast, setInputText };
  }

  it('reads the history first and keeps it, and the title', async () => {
    vi.spyOn(vaultService, 'getVaultPath').mockReturnValue(null);
    vi.spyOn(vaultService, 'loadConversation').mockResolvedValue(onDisk);
    const save = vi.spyOn(vaultService, 'saveConversation').mockResolvedValue();
    vi.spyOn(skillRegistry, 'buildSystemPrompt').mockReturnValue('system');
    serverMock.execute.mockResolvedValue({ content: 'Audible works on both.' });
    const { send } = render();

    await act(async () => { await send(summary, 'And audible on runs too', []); });

    const saved = save.mock.calls[0][0];
    expect(saved.messages.map(m => m.content)).toEqual([
      'Which recovery app?', 'Bevel or Athlytic.', 'And audible on runs too',
    ]);
    expect(saved.title).toBe('Native Apple Watch recovery complications');
    expect(saved.messagesLoaded).toBe(true);
    // The picker's effort stays the user's choice.
    expect(saved.effort).toBe('high');
    const [, , , sentMessages, , isFirstMessage] = serverMock.execute.mock.calls[0];
    expect(sentMessages).toHaveLength(3);
    expect(isFirstMessage).toBe(false);
  });

  it("sends nothing and hands the text back when the history can't be read", async () => {
    vi.spyOn(vaultService, 'loadConversation').mockResolvedValue(null);
    const save = vi.spyOn(vaultService, 'saveConversation').mockResolvedValue();
    const { send, showToast, setInputText } = render();

    await act(async () => { await send(summary, 'And audible on runs too', []); });

    expect(save).not.toHaveBeenCalled();
    expect(serverMock.execute).not.toHaveBeenCalled();
    expect(setInputText).toHaveBeenCalledWith('And audible on runs too');
    expect(showToast).toHaveBeenCalledWith(expect.stringContaining("wasn't sent"), 'error');
  });
});

describe('sendingClient', () => {
  const pointer = (coarse: boolean) =>
    vi.spyOn(window, 'matchMedia').mockReturnValue({ matches: coarse } as MediaQueryList);

  it('reports a touchscreen device as mobile', () => {
    pointer(true);
    expect(sendingClient()).toBe('mobile');
  });

  it('reports a mouse or trackpad device as desktop, however narrow the window', () => {
    pointer(false);
    expect(sendingClient()).toBe('desktop');
  });
});
