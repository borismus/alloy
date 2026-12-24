import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { readDir, stat, writeTextFile } from '@tauri-apps/plugin-fs';
import { FilesView } from './FilesView';
import { MarkdownContent } from './MarkdownContent';
import { FileOpenerContext } from '../contexts/FileOpenerContext';
import { fileKind, isListed, storageJson, storagePath, vaultRawUrl } from '../services/vaultFiles';

afterEach(cleanup);

const entry = (name: string, isDirectory = false, isSymlink = false) => ({ name, isDirectory, isFile: !isDirectory, isSymlink });

describe('vault file helpers', () => {
  it('hides hidden files everywhere and config.yaml at the root', () => {
    expect(isListed('', 'config.yaml')).toBe(false);
    expect(isListed('', '.storage.json')).toBe(false);
    expect(isListed('outputs/t', '.index.html.storage.json')).toBe(false);
    expect(isListed('outputs/t', 'config.yaml')).toBe(true);
    expect(isListed('', 'notes')).toBe(true);
  });

  it('keeps a page\'s data beside it, and only plain string maps within the limit', () => {
    expect(storagePath('outputs/t/index.html')).toBe('outputs/t/.index.html.storage.json');
    expect(storageJson({ been: '["Lola"]' })).toBe('{"been":"[\\"Lola\\"]"}');
    expect(storageJson({ n: 3 })).toBeNull();
    expect(storageJson(['a'])).toBeNull();
    expect(storageJson('x')).toBeNull();
    expect(storageJson({ big: 'x'.repeat(1024 * 1024) })).toBeNull();
  });

  it('encodes each path segment of a raw URL', () => {
    expect(vaultRawUrl('outputs/my task/a#b.html')).toBe('/api/vault/raw/outputs/my%20task/a%23b.html');
    expect(fileKind('a/b.HTML')).toBe('page');
    expect(fileKind('a/b.md')).toBe('markdown');
    expect(fileKind('a/b.zip')).toBe('other');
  });
});

describe('file chips', () => {
  it('open the file a coding task linked under its reply', () => {
    const open = vi.fn();
    render(
      <FileOpenerContext.Provider value={open}>
        <MarkdownContent content={'Done.\n\n**Files:** [index.html](<vault:outputs/t/index.html>) · [a b.md](<vault:outputs/t/a b.md>)'} />
      </FileOpenerContext.Provider>,
    );
    fireEvent.click(screen.getByText('a b.md'));
    expect(open).toHaveBeenCalledWith('outputs/t/a b.md');
    expect(screen.getByText('index.html').className).toContain('file-chip');
  });

  it('are plain text where nothing can open them', () => {
    render(<MarkdownContent content={'[index.html](<vault:outputs/t/index.html>)'} />);
    expect(screen.getByText('index.html').tagName).toBe('SPAN');
  });
});

describe('FilesView', () => {
  beforeEach(() => {
    vi.mocked(readDir).mockReset();
    vi.mocked(stat).mockReset();
    vi.mocked(writeTextFile).mockReset().mockResolvedValue(undefined);
  });

  it('lists a folder, folders first, without hidden files, links or config.yaml', async () => {
    vi.mocked(readDir).mockResolvedValue([
      entry('memory.md'), entry('config.yaml'), entry('.hidden'), entry('outputs', true), entry('elsewhere', true, true),
    ]);
    const onOpen = vi.fn();
    render(<FilesView path="" onOpen={onOpen} />);
    const list = await screen.findByRole('list', { name: 'Files in your vault' });
    expect(list.textContent).toMatch(/outputs.*memory\.md/);
    expect(list.textContent).not.toMatch(/config\.yaml|\.hidden|elsewhere/);
    fireEvent.click(screen.getByText('outputs'));
    expect(onOpen).toHaveBeenCalledWith('outputs');
  });

  it('runs a page sandboxed and saves only what its own frame posts', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    vi.mocked(stat).mockResolvedValue({ isDirectory: false, isFile: true } as Awaited<ReturnType<typeof stat>>);
    const { container } = render(<FilesView path="outputs/t/index.html" onOpen={vi.fn()} />);
    const frame = await vi.waitFor(() => {
      const f = container.querySelector('iframe');
      if (!f) throw new Error('no frame yet');
      return f;
    });
    expect(frame.getAttribute('src')).toBe('/api/vault/raw/outputs/t/index.html');
    expect(frame.getAttribute('sandbox')).toContain('allow-scripts');
    expect(frame.getAttribute('sandbox')).not.toContain('allow-same-origin');

    // Another window's message is ignored; the frame's own is saved.
    act(() => { window.dispatchEvent(new MessageEvent('message', { data: { alloyStorage: { x: 'evil' } }, source: window })); });
    act(() => { window.dispatchEvent(new MessageEvent('message', { data: { alloyStorage: { been: 'Lola' } }, source: frame.contentWindow })); });
    await act(async () => { vi.advanceTimersByTime(400); });
    expect(writeTextFile).toHaveBeenCalledTimes(1);
    expect(writeTextFile).toHaveBeenCalledWith('/outputs/t/.index.html.storage.json', '{"been":"Lola"}');
    vi.useRealTimers();
  });
});
