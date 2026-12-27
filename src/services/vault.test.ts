import { describe, it, expect, beforeEach, vi } from 'vitest';
import { VaultService } from './vault';
import * as dialog from '@tauri-apps/plugin-dialog';
import * as fs from '@tauri-apps/plugin-fs';
import * as yaml from 'js-yaml';
import { createMockConversation, createMockFileSystemEntry } from '../test/mocks';
import type { ScheduledTask } from '../types';

describe('VaultService', () => {
  let vaultService: VaultService;

  beforeEach(() => {
    vaultService = new VaultService();
    vi.clearAllMocks();
  });

  describe('selectVaultFolder', () => {
    it('should return selected folder path and initialize vault', async () => {
      const mockPath = '/test/vault/path';
      vi.mocked(dialog.open).mockResolvedValue(mockPath);
      vi.mocked(fs.exists).mockResolvedValue(false);
      vi.mocked(fs.mkdir).mockResolvedValue();
      vi.mocked(fs.writeTextFile).mockResolvedValue();

      const result = await vaultService.selectVaultFolder();

      expect(result).toBe(mockPath);
      expect(dialog.open).toHaveBeenCalledWith({
        directory: true,
        multiple: false,
        title: 'Select Alloy Vault Folder',
      });
    });

    it('should return null when no folder selected', async () => {
      vi.mocked(dialog.open).mockResolvedValue(null);

      const result = await vaultService.selectVaultFolder();

      expect(result).toBeNull();
    });

    it('should handle array return from dialog', async () => {
      vi.mocked(dialog.open).mockResolvedValue(['path1', 'path2']);

      const result = await vaultService.selectVaultFolder();

      expect(result).toBeNull();
    });
  });

  describe('saveAttachment', () => {
    it('keeps a text file\'s own extension, so the saved copy opens as what it is', async () => {
      vaultService.setVaultPath('/test/vault');
      vi.mocked(fs.exists).mockResolvedValue(true);
      vi.mocked(fs.readDir).mockResolvedValue([]);
      vi.mocked(fs.writeFile).mockResolvedValue();
      const save = (mime: string, name: string) =>
        vaultService.saveAttachment('conv-1', new Uint8Array([1]), mime, name);

      expect((await save('text/csv', 'Stock.CSV')).path).toMatch(/^attachments\/conv-1-file-\d{3}\.csv$/);
      expect((await save('text/markdown', 'notes.md')).path).toMatch(/\.md$/);
      expect((await save('text/plain', 'README')).path).toMatch(/\.txt$/);
      expect((await save('application/pdf', 'paper.pdf')).path).toMatch(/\.pdf$/);
      expect(await save('text/csv', 'Stock.CSV')).toMatchObject({ type: 'file', mimeType: 'text/csv', name: 'Stock.CSV' });
    });
  });

  describe('initializeVault', () => {
    it('should create conversations directory if it does not exist', async () => {
      const vaultPath = '/test/vault';
      vi.mocked(fs.exists).mockResolvedValue(false);
      vi.mocked(fs.mkdir).mockResolvedValue();
      vi.mocked(fs.writeTextFile).mockResolvedValue();

      await vaultService.initializeVault(vaultPath);

      expect(fs.mkdir).toHaveBeenCalledWith('/test/vault/conversations', { recursive: true });
    });

    it('should not create directories if they already exist', async () => {
      const vaultPath = '/test/vault';
      vi.mocked(fs.exists).mockResolvedValue(true);
      vi.mocked(fs.writeTextFile).mockResolvedValue();

      await vaultService.initializeVault(vaultPath);

      expect(fs.mkdir).not.toHaveBeenCalled();
    });

    it('should create default memory.md if it does not exist', async () => {
      const vaultPath = '/test/vault';
      vi.mocked(fs.exists).mockImplementation(async (p) => {
        // Only conversations directory exists
        return p === '/test/vault/conversations';
      });
      vi.mocked(fs.writeTextFile).mockResolvedValue();

      await vaultService.initializeVault(vaultPath);

      expect(fs.writeTextFile).toHaveBeenCalledWith(
        '/test/vault/memory.md',
        expect.stringContaining('# Memory')
      );
    });

    it('leaves config creation to the setup submission', async () => {
      vi.mocked(fs.exists).mockResolvedValue(false);
      await vaultService.initializeVault('/test/vault');
      expect(fs.writeTextFile).not.toHaveBeenCalledWith('/test/vault/config.yaml', expect.anything());
    });

    it('uses server-relative paths (not the absolute vault path) once a vault is bound', async () => {
      // Regression: passing the absolute path to /api/fs/* makes the server
      // re-root it under the vault, producing a doubled path. After
      // setVaultPath, fs ops must target the server-relative base ('/').
      // (The real path-join shim collapses leading slashes; the test mock
      // doesn't, hence the slash-insensitive matchers below.)
      vaultService.setVaultPath('/Users/me/vault');
      vi.mocked(fs.exists).mockResolvedValue(false);
      vi.mocked(fs.mkdir).mockResolvedValue();
      vi.mocked(fs.writeTextFile).mockResolvedValue();

      await vaultService.initializeVault('/Users/me/vault');

      expect(fs.mkdir).toHaveBeenCalledWith(expect.stringMatching(/^\/+conversations$/), { recursive: true });
      expect(fs.writeTextFile).toHaveBeenCalledWith(expect.stringMatching(/^\/+memory\.md$/), expect.stringContaining('# Memory'));
      // Crucially, never the doubled absolute path.
      expect(fs.writeTextFile).not.toHaveBeenCalledWith(
        '/Users/me/vault/memory.md',
        expect.anything()
      );
    });
  });

  describe('note path resolution', () => {
    beforeEach(() => {
      vaultService.setVaultPath('/Users/me/vault');
    });

    it('readNote reads memory.md from the server-relative root, not the absolute path', async () => {
      vi.mocked(fs.exists).mockResolvedValue(true);
      vi.mocked(fs.readTextFile).mockResolvedValue('real memory');

      const content = await vaultService.readNote('memory.md');

      expect(content).toBe('real memory');
      expect(fs.readTextFile).toHaveBeenCalledWith(expect.stringMatching(/^\/+memory\.md$/));
      // Never the absolute vault path (which the server would double).
      expect(fs.readTextFile).not.toHaveBeenCalledWith('/Users/me/vault/memory.md');
    });

    it('readNote reads regular notes from /notes', async () => {
      vi.mocked(fs.exists).mockResolvedValue(true);
      vi.mocked(fs.readTextFile).mockResolvedValue('a note');

      await vaultService.readNote('hello.md');

      expect(fs.readTextFile).toHaveBeenCalledWith(expect.stringMatching(/^\/+notes\/hello\.md$/));
    });

    it('readNote returns null when the file does not exist', async () => {
      vi.mocked(fs.exists).mockResolvedValue(false);

      expect(await vaultService.readNote('missing.md')).toBeNull();
      expect(fs.readTextFile).not.toHaveBeenCalled();
    });

    it('getNoteFilePath returns the absolute path (for markSelfWrite / OS ops)', async () => {
      expect(await vaultService.getNoteFilePath('memory.md')).toBe('/Users/me/vault/memory.md');
      expect(await vaultService.getNoteFilePath('hello.md')).toBe('/Users/me/vault/notes/hello.md');
    });
  });

  describe('loadConfig', () => {
    it('should return null if vault path is not set', async () => {
      const result = await vaultService.loadConfig();
      expect(result).toBeNull();
    });

    it('should fetch the resolved config from the server', async () => {
      vaultService.setVaultPath('/test/vault');
      const cfg = { version: 2, defaultModel: 'openrouter/x', providers: [{ id: 'openrouter', kind: 'openai_compatible' }] };
      const fetchMock = vi.fn().mockResolvedValue({ ok: true, json: async () => cfg });
      vi.stubGlobal('fetch', fetchMock);
      const result = await vaultService.loadConfig();
      expect(result).toEqual(cfg);
      expect(fetchMock).toHaveBeenCalledWith(expect.stringContaining('/api/config'), expect.anything());
      vi.unstubAllGlobals();
    });

    it('propagates a failed read so setup cannot mistake it for a missing config', async () => {
      vaultService.setVaultPath('/test/vault');
      vi.stubGlobal('fetch', vi.fn(async () => Response.json({ error: 'Invalid config.yaml at line 74' }, { status: 400 })));
      try {
        await expect(vaultService.loadConfig()).rejects.toThrow('line 74');
        await expect(vaultService.loadStartup()).rejects.toThrow('line 74');
      } finally {
        vi.unstubAllGlobals();
      }
    });
  });

  describe('updateModelPreferences', () => {
    it('posts the default, its effort and favorites together and rejects failed writes', async () => {
      vaultService.setVaultPath('/test/vault');
      const fetchMock = vi.fn()
        .mockResolvedValueOnce({ ok: true, status: 200 })
        .mockResolvedValueOnce({ ok: false, status: 500 });
      vi.stubGlobal('fetch', fetchMock);

      try {
        await vaultService.updateModelPreferences({
          defaultModel: 'provider/default',
          defaultEffort: 'high',
          favoriteModels: ['provider/default', 'provider/favorite'],
        });
        const [, request] = fetchMock.mock.calls[0];
        expect(fetchMock.mock.calls[0][0]).toContain('/api/config/model-preferences');
        expect(JSON.parse(request.body)).toEqual({
          defaultModel: 'provider/default',
          defaultEffort: 'high',
          favoriteModels: ['provider/default', 'provider/favorite'],
        });

        await expect(vaultService.updateModelPreferences({ defaultModel: 'provider/other', favoriteModels: [] }))
          .rejects.toThrow('HTTP 500');
        // No effort is sent as null, which clears the saved one.
        expect(JSON.parse(fetchMock.mock.calls[1][1].body).defaultEffort).toBeNull();
      } finally {
        vi.unstubAllGlobals();
      }
    });
  });

  describe('saveConversation', () => {
    it('should do nothing if vault path is not set', async () => {
      const mockConversation = createMockConversation();

      await vaultService.saveConversation(mockConversation);

      expect(fs.writeTextFile).not.toHaveBeenCalled();
    });

    it('refuses a conversation whose messages were never read, and writes nothing', async () => {
      // A summary's empty messages would replace the whole history on disk.
      vaultService.setVaultPath('/test/vault');
      vi.mocked(fs.readDir).mockResolvedValue([]);
      const summary = createMockConversation({
        id: 'conv-summary',
        messagesLoaded: false,
        messages: [{ role: 'user', content: 'only the newest', timestamp: '2024-01-01T10:00:00Z' }],
      });

      await expect(vaultService.saveConversation(summary)).rejects.toThrow('never read');
      expect(fs.writeTextFile).not.toHaveBeenCalled();
      expect(fs.remove).not.toHaveBeenCalled();
    });

    it('preserves the private marker the backend set', async () => {
      // The marker is what keeps a conversation out of cloud models' reach. The
      // frontend rewrites the whole file on every save, so dropping an unknown
      // field here would silently re-expose it.
      vaultService.setVaultPath('/test/vault');
      const mockConversation = createMockConversation({
        id: 'conv-private',
        private: true,
        messages: [
          { role: 'user', content: 'Hello', timestamp: '2024-01-01T10:00:00Z' },
        ],
      });
      vi.mocked(fs.writeTextFile).mockResolvedValue();
      vi.mocked(fs.exists).mockResolvedValue(true);
      vi.mocked(fs.readDir).mockResolvedValue([]);

      await vaultService.saveConversation(mockConversation);

      const yamlCall = vi.mocked(fs.writeTextFile).mock.calls.find(([p]) =>
        String(p).endsWith('.yaml'),
      );
      expect(yamlCall).toBeDefined();
      const written = String(yamlCall![1]);
      expect(written).toContain('private: true');
      // In the header, ahead of messages, where the backend's short read finds it.
      expect(written.indexOf('private: true')).toBeLessThan(written.indexOf('messages:'));
    });

    it('should save conversation to yaml file', async () => {
      vaultService.setVaultPath('/test/vault');
      // Need to include messages so conversation is saved (empty messages are filtered)
      const mockConversation = createMockConversation({
        id: 'conv-123',
        messages: [
          { role: 'user', content: 'Hello', timestamp: '2024-01-01T10:00:00Z' },
        ],
      });
      vi.mocked(fs.writeTextFile).mockResolvedValue();
      vi.mocked(fs.exists).mockResolvedValue(true);
      vi.mocked(fs.readDir).mockResolvedValue([]); // No existing file

      await vaultService.saveConversation(mockConversation);

      // Verify yaml file was written (filename may include slug if title exists)
      const yamlCall = vi.mocked(fs.writeTextFile).mock.calls.find(
        call => (call[0] as string).includes('conv-123') && (call[0] as string).endsWith('.yaml')
      );
      expect(yamlCall).toBeDefined();

      // Only the YAML: no Markdown preview is written beside it.
      const mdCall = vi.mocked(fs.writeTextFile).mock.calls.find(
        call => (call[0] as string).endsWith('.md')
      );
      expect(mdCall).toBeUndefined();
    });

    it('keeps a failed or stopped turn’s reasoning when the conversation is saved again', async () => {
      vaultService.setVaultPath('/test/vault');
      vi.mocked(fs.readDir).mockResolvedValue([]);
      vi.mocked(fs.exists).mockResolvedValue(false);
      const conversation = createMockConversation({
        messages: [
          { role: 'assistant', content: '', error: 'connection lost', partialReasoning: 'Checking fares', timestamp: 'one' },
          { role: 'assistant', content: '', partialReasoning: 'Stopped here', timestamp: 'two' },
          { role: 'user', content: 'Continue', timestamp: 'three' },
        ],
      });
      await vaultService.saveConversation(conversation);
      const saved = vi.mocked(fs.writeTextFile).mock.calls.find(([path]) => String(path).endsWith('.yaml'))?.[1];
      expect(saved).toContain('error: connection lost');
      expect(saved).toContain('partialReasoning: Checking fares');
      expect(saved).toContain('partialReasoning: Stopped here');
    });

    // Regression: a failed turn is stored as empty content plus `error` (and
    // usually toolUse). The empty-message filter used to drop it, so the next
    // save silently erased the previous failure and its tool history.
    it('keeps text-less messages that carry an error, tools, or attachments', async () => {
      vaultService.setVaultPath('/test/vault');
      const mockConversation = createMockConversation({
        id: 'conv-keep',
        messages: [
          { role: 'user', content: 'Do the thing', timestamp: '2024-01-01T10:00:00Z' },
          {
            id: 'msg-failed',
            role: 'assistant',
            content: '',
            timestamp: '2024-01-01T10:01:00Z',
            error: 'model used tools but returned no final text',
            toolUse: [{ type: 'search_directory', result: 'nothing' }],
          },
          {
            id: 'msg-tools-only',
            role: 'assistant',
            content: '',
            timestamp: '2024-01-01T10:02:00Z',
            toolUse: [{ type: 'web_search', result: 'partial' }],
          },
          // Genuinely empty: still dropped.
          { role: 'assistant', content: '   ', timestamp: '2024-01-01T10:03:00Z' },
        ],
      });
      vi.mocked(fs.writeTextFile).mockResolvedValue();
      vi.mocked(fs.exists).mockResolvedValue(true);
      vi.mocked(fs.readDir).mockResolvedValue([]);

      await vaultService.saveConversation(mockConversation);

      const yamlCall = vi.mocked(fs.writeTextFile).mock.calls.find(
        call => (call[0] as string).includes('conv-keep') && (call[0] as string).endsWith('.yaml')
      );
      expect(yamlCall).toBeDefined();
      const written = yamlCall![1] as string;
      expect(written).toContain('msg-failed');
      expect(written).toContain('model used tools but returned no final text');
      expect(written).toContain('msg-tools-only');
      // The content-less, tool-less, error-less message is still filtered out.
      expect(written).not.toContain('10:03:00Z');
    });
  });

  describe('loadConversations', () => {
    it('should return empty array if vault path is not set', async () => {
      const result = await vaultService.loadConversations();
      expect(result).toEqual([]);
    });

    it('should return empty array if conversations directory does not exist', async () => {
      vaultService.setVaultPath('/test/vault');
      vi.mocked(fs.exists).mockResolvedValue(false);

      const result = await vaultService.loadConversations();

      expect(result).toEqual([]);
    });

    it('should load and parse all conversation files', async () => {
      vaultService.setVaultPath('/test/vault');
      const conv1 = createMockConversation({ id: 'conv-1', created: '2024-01-01T10:00:00Z', updated: '2024-01-01T10:00:00Z' });
      const conv2 = createMockConversation({ id: 'conv-2', created: '2024-01-02T10:00:00Z', updated: '2024-01-02T10:00:00Z' });

      vi.mocked(fs.exists).mockResolvedValue(true);
      vi.mocked(fs.readDir).mockResolvedValue([
        createMockFileSystemEntry('conv-1.yaml'),
        createMockFileSystemEntry('conv-2.yaml'),
      ]);
      vi.mocked(fs.readTextFile)
        .mockResolvedValueOnce(yaml.dump(conv1))
        .mockResolvedValueOnce(yaml.dump(conv2));

      const result = await vaultService.loadConversations();

      expect(result).toHaveLength(2);
      // Should be sorted by updated date, newest first
      expect(result[0].id).toBe('conv-2');
      expect(result[1].id).toBe('conv-1');
    });

    it('should ignore non-yaml files', async () => {
      vaultService.setVaultPath('/test/vault');
      vi.mocked(fs.exists).mockResolvedValue(true);
      vi.mocked(fs.readDir).mockResolvedValue([
        createMockFileSystemEntry('conv-1.yaml'),
        createMockFileSystemEntry('readme.txt'),
        createMockFileSystemEntry('conv-2.yaml'),
      ]);

      const conv1 = createMockConversation({ id: 'conv-1' });
      const conv2 = createMockConversation({ id: 'conv-2' });
      vi.mocked(fs.readTextFile)
        .mockResolvedValueOnce(yaml.dump(conv1))
        .mockResolvedValueOnce(yaml.dump(conv2));

      const result = await vaultService.loadConversations();

      expect(result).toHaveLength(2);
      expect(fs.readTextFile).toHaveBeenCalledTimes(2);
    });
  });

  describe('loadConversation', () => {
    it('should return null if vault path is not set', async () => {
      const result = await vaultService.loadConversation('conv-123');
      expect(result).toBeNull();
    });

    it('should load and parse conversation file', async () => {
      vaultService.setVaultPath('/test/vault');
      const mockConversation = createMockConversation({ id: 'conv-123' });
      vi.mocked(fs.exists).mockResolvedValue(true);
      vi.mocked(fs.readDir).mockResolvedValue([
        createMockFileSystemEntry('conv-123.yaml'),
      ]);
      vi.mocked(fs.readTextFile).mockResolvedValue(yaml.dump(mockConversation));

      const result = await vaultService.loadConversation('conv-123');

      expect(result).toEqual(mockConversation);
      expect(fs.readTextFile).toHaveBeenCalledWith('//conversations/conv-123.yaml');
    });

    it('keeps unquoted YAML timestamps as strings for value comparison', async () => {
      vaultService.setVaultPath('/test/vault');
      vi.mocked(fs.exists).mockResolvedValue(true);
      vi.mocked(fs.readDir).mockResolvedValue([
        createMockFileSystemEntry('conv-123.yaml'),
      ]);
      // Real vault files use unquoted ISO values. js-yaml's default schema
      // converts these to a fresh Date on each parse, making `!==` report a
      // change on every focus even when the timestamp text is identical.
      vi.mocked(fs.readTextFile).mockResolvedValue(`
id: conv-123
created: 2024-01-01T10:00:00.000Z
updated: 2024-01-01T10:05:00.000Z
model: claude-cli/sonnet
messages: []
`);

      const result = await vaultService.loadConversation('conv-123');

      expect(result?.created).toBe('2024-01-01T10:00:00.000Z');
      expect(result?.updated).toBe('2024-01-01T10:05:00.000Z');
      expect(typeof result?.updated).toBe('string');
    });

    it('should return null if conversation file does not exist', async () => {
      vaultService.setVaultPath('/test/vault');
      vi.mocked(fs.exists).mockResolvedValue(false);

      const result = await vaultService.loadConversation('conv-123');

      expect(result).toBeNull();
    });
  });

  describe('getVaultPath and setVaultPath', () => {
    it('should get and set vault path', () => {
      expect(vaultService.getVaultPath()).toBeNull();

      vaultService.setVaultPath('/test/vault');
      expect(vaultService.getVaultPath()).toBe('/test/vault');
    });
  });

  describe('getConversationFilePath', () => {
    it('should return null if vault path is not set', async () => {
      const result = await vaultService.getConversationFilePath('conv-123');
      expect(result).toBeNull();
    });

    it('should return file path if conversation exists', async () => {
      vaultService.setVaultPath('/test/vault');
      vi.mocked(fs.exists).mockResolvedValue(true);
      vi.mocked(fs.readDir).mockResolvedValue([
        createMockFileSystemEntry('conv-123.yaml'),
      ]);

      const result = await vaultService.getConversationFilePath('conv-123');

      expect(result).toBe('/test/vault/conversations/conv-123.yaml');
    });

    it('should return null if conversation does not exist', async () => {
      vaultService.setVaultPath('/test/vault');
      vi.mocked(fs.exists).mockResolvedValue(false);

      const result = await vaultService.getConversationFilePath('conv-123');

      expect(result).toBeNull();
    });
  });

  describe('generateSlug', () => {
    it('should convert title to URL-friendly slug', () => {
      expect(vaultService.generateSlug('Hello World')).toBe('hello-world');
      expect(vaultService.generateSlug('Test 123!')).toBe('test-123');
      expect(vaultService.generateSlug('Multiple   Spaces')).toBe('multiple-spaces');
      expect(vaultService.generateSlug('Special@#$Chars')).toBe('special-chars');
    });

    it('should remove leading and trailing hyphens', () => {
      expect(vaultService.generateSlug('---test---')).toBe('test');
      expect(vaultService.generateSlug('!@#test!@#')).toBe('test');
    });

    it('should limit slug to 50 characters', () => {
      const longTitle = 'a'.repeat(100);
      const slug = vaultService.generateSlug(longTitle);
      expect(slug.length).toBe(50);
    });
  });

  describe('buildTimeline', () => {
    it('names an output for its thread and dates it by its newest file', () => {
      const thread = {
        id: '2026-12-23-2151-901e', title: 'Seattle date night map', model: 'claude-cli/opus',
        created: '2026-12-23T21:51:00Z', updated: '2026-12-23T22:00:00Z', messages: [],
      };
      const items = vaultService.buildTimeline([thread], [], [], [
        { folder: 'outputs/2026-12-23-2151-901e-seattle-date-night-map', files: ['index.html'], modified: 1766530000000 },
        { folder: 'outputs/demo-task', files: ['a.md'], modified: 1 },
      ]);
      const outputs = items.filter(i => i.type === 'output');
      expect(outputs.map(o => [o.id, o.title, o.lastUpdated, o.threadId])).toEqual([
        ['outputs/2026-12-23-2151-901e-seattle-date-night-map', 'Seattle date night map', 1766530000000, '2026-12-23-2151-901e'],
        ['outputs/demo-task', 'demo-task', 1, undefined],
      ]);
    });

    const makeTask = (overrides: Partial<ScheduledTask>): ScheduledTask => ({
      id: 'task-1',
      created: '2024-01-01T00:00:00Z',
      updated: '2024-01-01T00:00:00Z',
      title: 'Task',
      model: 'openrouter/test',
      enabled: true,
      prompt: 'do it',
      schedule: { cron: '0 8 * * *', timezone: 'UTC' },
      messages: [],
      ...overrides,
    });

    it('orders an edited task by its edit time', () => {
      const edited = makeTask({
        id: 'edited',
        updated: '2024-03-01T00:00:00Z',
        lastRunAt: '2024-02-01T00:00:00Z',
        lastDeliveredAt: '2024-01-15T00:00:00Z',
      });
      const delivered = makeTask({
        id: 'delivered',
        updated: '2024-01-01T00:00:00Z',
        lastDeliveredAt: '2024-02-15T00:00:00Z',
      });

      const items = vaultService.buildTimeline([], [], [delivered, edited]);

      expect(items.map(i => i.id)).toEqual(['edited', 'delivered']);
      expect(items[0].lastUpdated).toBe(new Date('2024-03-01T00:00:00Z').getTime());
    });

    it('ignores run bookkeeping that stamped `updated` alongside `lastRunAt`', () => {
      // Legacy/no-delivery runs wrote `updated === lastRunAt`; those must not
      // bubble a task that produced nothing to the top of the timeline.
      const ranButSkipped = makeTask({
        id: 'ran',
        updated: '2024-05-01T00:00:00Z',
        lastRunAt: '2024-05-01T00:00:00Z',
        lastDeliveredAt: '2024-01-10T00:00:00Z',
      });
      const delivered = makeTask({
        id: 'delivered',
        lastDeliveredAt: '2024-02-15T00:00:00Z',
      });

      const items = vaultService.buildTimeline([], [], [ranButSkipped, delivered]);

      expect(items.map(i => i.id)).toEqual(['delivered', 'ran']);
    });

    it('bubbles a task whose latest run failed to the failure time', () => {
      const failing = makeTask({
        id: 'failing',
        lastRunAt: '2024-06-01T00:00:00Z',
        lastDeliveredAt: '2024-01-10T00:00:00Z',
        history: [
          { timestamp: '2024-06-01T00:00:00Z', result: 'error', reasoning: '', error: 'connection closed' },
          { timestamp: '2024-05-31T00:00:00Z', result: 'error', reasoning: '', error: 'connection closed' },
        ],
      });
      const delivered = makeTask({
        id: 'delivered',
        lastDeliveredAt: '2024-05-15T00:00:00Z',
      });

      const items = vaultService.buildTimeline([], [], [delivered, failing]);

      expect(items.map(i => i.id)).toEqual(['failing', 'delivered']);
      expect(items[0].lastUpdated).toBe(new Date('2024-06-01T00:00:00Z').getTime());
    });

    it('does not bubble a task for an older failure or a skipped run', () => {
      // Only the latest attempt counts: once a run succeeds or is skipped,
      // the earlier failure no longer reorders the task.
      const recovered = makeTask({
        id: 'recovered',
        lastDeliveredAt: '2024-01-10T00:00:00Z',
        history: [
          { timestamp: '2024-06-02T00:00:00Z', result: 'skipped', reasoning: 'nothing new' },
          { timestamp: '2024-06-01T00:00:00Z', result: 'error', reasoning: '', error: 'boom' },
        ],
      });
      const delivered = makeTask({
        id: 'delivered',
        lastDeliveredAt: '2024-05-15T00:00:00Z',
      });

      const items = vaultService.buildTimeline([], [], [recovered, delivered]);

      expect(items.map(i => i.id)).toEqual(['delivered', 'recovered']);
    });

    it('falls back to created when a task has never run or been edited', () => {
      const fresh = makeTask({ id: 'fresh', created: '2024-04-01T00:00:00Z', updated: '' });

      const items = vaultService.buildTimeline([], [], [fresh]);

      expect(items[0].lastUpdated).toBe(new Date('2024-04-01T00:00:00Z').getTime());
    });
  });

  describe('renameConversation', () => {
    it('should return null if vault path is not set', async () => {
      const result = await vaultService.renameConversation('old-id', 'New Title');
      expect(result).toBeNull();
    });

    it('should return null if conversation does not exist', async () => {
      vaultService.setVaultPath('/test/vault');
      vi.mocked(fs.exists).mockResolvedValue(true);
      vi.mocked(fs.readDir).mockResolvedValue([]); // No files found

      const result = await vaultService.renameConversation('conv-123', 'New Title');

      expect(result).toBeNull();
    });

    it('should rename conversation and update file', async () => {
      vaultService.setVaultPath('/test/vault');
      // ID format: YYYY-MM-DD-HHMM-hash (core ID stays the same)
      const coreId = '2024-01-01-1234-abcd';
      const oldFilename = `${coreId}-old-slug.yaml`;
      const newTitle = 'New Amazing Title';
      const oldConversation = createMockConversation({
        id: coreId,
        title: 'Old Title',
        messages: [
          { role: 'user', timestamp: '2024-01-01T10:00:00Z', content: 'Hello' },
        ],
      });

      vi.mocked(fs.exists).mockResolvedValue(true);
      vi.mocked(fs.readDir).mockResolvedValue([
        createMockFileSystemEntry(oldFilename),
      ]);
      vi.mocked(fs.readTextFile).mockResolvedValue(yaml.dump(oldConversation));
      vi.mocked(fs.writeTextFile).mockResolvedValue();
      vi.mocked(fs.remove).mockResolvedValue();

      const result = await vaultService.renameConversation(coreId, newTitle);

      expect(result).toBeDefined();
      expect(result?.title).toBe(newTitle);
      // ID stays the same - only filename changes
      expect(result?.id).toBe(coreId);

      // Should have written new yaml file with new slug
      const yamlCall = vi.mocked(fs.writeTextFile).mock.calls.find(
        call => (call[0] as string).includes('new-amazing-title.yaml')
      );
      expect(yamlCall).toBeDefined();
    });

    it('should preserve conversation data when renaming', async () => {
      vaultService.setVaultPath('/test/vault');
      // ID format: YYYY-MM-DD-HHMM-hash (core ID)
      const coreId = '2024-01-01-1234-abcd';
      const oldConversation = createMockConversation({
        id: coreId,
        title: 'Old Title',
        messages: [
          { role: 'user', timestamp: '2024-01-01T10:00:00Z', content: 'Hello' },
          { role: 'assistant', timestamp: '2024-01-01T10:00:01Z', content: 'Hi there!' }
        ]
      });

      vi.mocked(fs.exists).mockResolvedValue(true);
      vi.mocked(fs.readDir).mockResolvedValue([
        createMockFileSystemEntry(`${coreId}-old-slug.yaml`),
      ]);
      vi.mocked(fs.readTextFile).mockResolvedValue(yaml.dump(oldConversation));
      vi.mocked(fs.writeTextFile).mockResolvedValue();
      vi.mocked(fs.remove).mockResolvedValue();

      const result = await vaultService.renameConversation(coreId, 'New Title');

      expect(result?.messages).toEqual(oldConversation.messages);
      expect(result?.created).toBe(oldConversation.created);
      expect(result?.model).toBe(oldConversation.model);
      // ID should stay the same
      expect(result?.id).toBe(coreId);
    });
  });
});
