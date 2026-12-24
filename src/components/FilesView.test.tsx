import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { readDir, stat, writeTextFile } from '@tauri-apps/plugin-fs';
import { openUrl } from '@tauri-apps/plugin-opener';
import { FilesView } from './FilesView';
import { MarkdownContent } from './MarkdownContent';
import { FileOpenerContext } from '../contexts/FileOpenerContext';
import { displayName, fileKind, formatSize, isListed, kindLabel, storageJson, storagePath, vaultRawUrl } from '../services/vaultFiles';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));

afterEach(cleanup);

const entry = (name: string, isDirectory = false, isSymlink = false) => ({ name, isDirectory, isFile: !isDirectory, isSymlink });

describe('vault file helpers', () => {
  it('shows a conversation-named entry as its words and date, anything else as is', () => {
    expect(displayName('2026-12-23-2151-901e-seattle-date-night-map', true)).toEqual({
      title: 'Seattle date night map',
      date: new Date(2026, 11, 23, 21, 51),
    });
    expect(displayName('2026-12-23-2151-901e-seattle-map.yaml', false).title).toBe('Seattle map');
    // A dot in a folder's name isn't an extension.
    expect(displayName('v1.2', true)).toEqual({ title: 'v1.2' });
    expect(displayName('demo-task', true)).toEqual({ title: 'demo-task' });
    expect(displayName('2026-12-23-2151-901e', true).title).toBe('2026-12-23-2151-901e');
  });

  it('names kinds and sizes in words', () => {
    expect(kindLabel('a/index.html')).toBe('Web page');
    expect(kindLabel('places.json')).toBe('JSON file');
    expect(kindLabel('shot.png')).toBe('PNG image');
    expect(kindLabel('Makefile')).toBe('File');
    expect(formatSize(974)).toBe('974 B');
    expect(formatSize(1640)).toBe('1.6 KB');
    expect(formatSize(52 * 1024)).toBe('52 KB');
    expect(formatSize(3.5 * 1024 * 1024)).toBe('3.5 MB');
  });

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
  it('open the file a VM thread linked under its reply', () => {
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

  it('lists VM threads\' folders newest first, by their words, with each file\'s details', async () => {
    vi.mocked(readDir).mockResolvedValue([
      entry('demo-task', true),
      entry('2026-12-20-1012-77aa-grocery-price-tracker', true),
      entry('notes.md'),
      entry('2026-12-23-2151-901e-seattle-date-night-map', true),
    ]);
    vi.mocked(stat).mockImplementation(async p => ({
      isDirectory: !String(p).endsWith('.md'), isFile: String(p).endsWith('.md'), size: 2048, mtime: null,
    }) as Awaited<ReturnType<typeof stat>>);
    const onOpen = vi.fn();
    render(<FilesView path="outputs" onOpen={onOpen} />);
    const list = await screen.findByRole('list', { name: 'Files in outputs' });
    const names = [...list.querySelectorAll('.files-row-name')].map(n => n.textContent);
    expect(names).toEqual(['Seattle date night map', 'Grocery price tracker', 'demo-task', 'notes.md']);
    await vi.waitFor(() => expect(list.textContent).toContain('Markdown · 2.0 KB'));
    fireEvent.click(screen.getByText('Seattle date night map'));
    expect(onOpen).toHaveBeenCalledWith('outputs/2026-12-23-2151-901e-seattle-date-night-map');
  });

  it('steps back up through the folders on the way', async () => {
    vi.mocked(stat).mockResolvedValue({ isDirectory: false, isFile: true, size: 10, mtime: null } as Awaited<ReturnType<typeof stat>>);
    const onOpen = vi.fn();
    render(<FilesView path="outputs/2026-12-23-2151-901e-seattle-date-night-map/shot.png" onOpen={onOpen} />);
    const trail = await screen.findByRole('navigation', { name: 'Folder path' });
    expect(trail.textContent).toBe('Files/outputs/Seattle date night map/shot.png');
    fireEvent.click(screen.getByRole('button', { name: 'Seattle date night map' }));
    expect(onOpen).toHaveBeenCalledWith('outputs/2026-12-23-2151-901e-seattle-date-night-map');
    fireEvent.click(screen.getByRole('button', { name: 'Files' }));
    expect(onOpen).toHaveBeenCalledWith('');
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

  it('opens a page, but nothing else, in the browser', async () => {
    vi.mocked(stat).mockResolvedValue({ isDirectory: false, isFile: true } as Awaited<ReturnType<typeof stat>>);
    render(<FilesView path="outputs/t/my page.html" onOpen={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Open in browser' }));
    expect(openUrl).toHaveBeenCalledWith('/api/vault/raw/outputs/t/my%20page.html');
    cleanup();

    render(<FilesView path="outputs/t/notes.md" onOpen={vi.fn()} />);
    await vi.waitFor(() => expect(stat).toHaveBeenCalledWith('/outputs/t/notes.md'));
    expect(screen.queryByRole('button', { name: 'Open in browser' })).toBeNull();
  });
});
