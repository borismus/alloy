import { describe, expect, it } from 'vitest';
import { agentModels, briefIndex, briefText, isVmThread, RECAST_NOTICE } from './vmThread';

describe('isVmThread', () => {
  it('is a conversation with a workspace', () => {
    expect(isVmThread({ workspace: { agent: 'claude' } })).toBe(true);
    expect(isVmThread({})).toBe(false);
    expect(isVmThread(null)).toBe(false);
  });
});

describe('briefText', () => {
  it('drops the link back to the parent', () => {
    const brief = 'Make hello.html.\n\nNo build step.\n\n---\nStarted as a thread from [[conversations/2026-12-24-2331-71e2]].';
    expect(briefText(brief)).toBe('Make hello.html.\n\nNo build step.');
  });

  it('keeps a brief without one as written, rules included', () => {
    const brief = 'Before\n\n---\nAfter';
    expect(briefText(brief)).toBe(brief);
  });
});

describe('agentModels', () => {
  it("offers only the agent provider's models", () => {
    const models = [
      { key: 'claude-cli/opus', name: 'Opus' },
      { key: 'claude-cli/sonnet', name: 'Sonnet' },
      { key: 'openrouter/anthropic/claude-sonnet-4.6', name: 'Sonnet 4.6' },
    ];
    expect(agentModels('claude-cli/opus', models).map(m => m.key)).toEqual(['claude-cli/opus', 'claude-cli/sonnet']);
  });
});

describe('briefIndex', () => {
  const message = (role: 'user' | 'assistant' | 'log', content: string) =>
    ({ id: content, role, timestamp: 'x', content });
  it('is the first message of a VM thread, the one after the move in a recast chat, and none otherwise', () => {
    const workspace = { agent: 'claude' };
    expect(briefIndex({ workspace, messages: [message('user', 'brief')] })).toBe(0);
    expect(briefIndex({
      workspace,
      messages: [message('user', 'hi'), message('assistant', 'on it'), message('log', RECAST_NOTICE), message('user', 'brief')],
    })).toBe(3);
    expect(briefIndex({ messages: [message('user', 'hi')] })).toBe(-1);
  });
});
