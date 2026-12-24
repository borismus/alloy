import { describe, expect, it } from 'vitest';
import type { Message } from '../types';
import { agentModels, briefText, isVmThread, outputsFolder } from './vmThread';

const assistant = (content: string): Message => ({ role: 'assistant', content, timestamp: '' } as Message);
const user = (content: string): Message => ({ role: 'user', content, timestamp: '' } as Message);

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

describe('outputsFolder', () => {
  it('is the folder of the latest file link a reply carries', () => {
    const messages = [
      user('brief'),
      assistant('**Files:** [a.html](<vault:outputs/2026-12-23-2336-33a7-hi-doggie/a.html>)'),
      user('again'),
      assistant('Done, see [b](<vault:outputs/2026-12-23-2336-33a7-hi-doggie/sub/b.png>).'),
    ];
    expect(outputsFolder(messages)).toBe('outputs/2026-12-23-2336-33a7-hi-doggie');
  });

  it('ignores links the user wrote and is undefined before any file is handed back', () => {
    expect(outputsFolder([user('see vault:outputs/x/y.txt'), assistant('Working on it.')])).toBeUndefined();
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
