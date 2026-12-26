import type React from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { readDir, readTextFile, stat, writeTextFile } from '@tauri-apps/plugin-fs';
import { openUrl } from '@tauri-apps/plugin-opener';
import { OutputView } from './OutputView';
import { MarkdownContent } from './MarkdownContent';
import { FileOpenerContext } from '../contexts/FileOpenerContext';
import {
  describeOutput, displayName, fileKind, formatSize, isPageOutput, kindLabel, listFiles, mainFile, outputFolderOf,
  storageJson, storagePath, threadFor, vaultRawUrl,
} from '../services/vaultFiles';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));

afterEach(cleanup);

const entry = (name: string, isDirectory = false, isSymlink = false) => ({ name, isDirectory, isFile: !isDirectory, isSymlink });

/** A VM thread's folder: a page, its data, and a picture in a subfolder. */
function mockFolder() {
  vi.mocked(readDir).mockImplementation(async p => {
    switch (String(p)) {
      case '/outputs': return [entry('2026-12-20-1012-77aa-grocery-price-tracker', true), entry('demo-task', true), entry('2026-12-23-2151-901e-seattle-date-night-map', true)];
      case '/outputs/2026-12-23-2151-901e-seattle-date-night-map': return [entry('places.json'), entry('index.html'), entry('assets', true)];
      case '/outputs/2026-12-23-2151-901e-seattle-date-night-map/assets': return [entry('shot.png')];
      case '/outputs/2026-12-20-1012-77aa-grocery-price-tracker': return [entry('prices.csv'), entry('chart.png')];
      case '/outputs/site': return [entry('index.html'), entry('app.js'), entry('style.css')];
      default: return [];
    }
  });
  vi.mocked(stat).mockResolvedValue({ isDirectory: false, isFile: true, size: 2048, mtime: null } as Awaited<ReturnType<typeof stat>>);
}

beforeEach(() => {
  vi.mocked(readDir).mockReset();
  vi.mocked(stat).mockReset();
  vi.mocked(writeTextFile).mockReset().mockResolvedValue(undefined);
  vi.mocked(readTextFile).mockReset().mockResolvedValue('{"places": []}');
  vi.mocked(openUrl).mockReset();
});

describe('vault file helpers', () => {
  it('finds the folder a file is in, its files and its main one', async () => {
    expect(outputFolderOf('outputs/t/site/app.js')).toBe('outputs/t');
    expect(outputFolderOf('outputs/t')).toBe('outputs/t');
    expect(mainFile(['assets/shot.png', 'places.json', 'README.md', 'index.html'])).toBe('index.html');
    expect(mainFile(['notes.md', 'chart.png', 'data.csv'])).toBe('chart.png');
    expect(mainFile(['site/index.html', 'Makefile'])).toBe('Makefile');
    expect(mainFile([])).toBeUndefined();

    vi.mocked(readDir).mockImplementation(async p => (String(p) === '/outputs/t'
      ? [entry('index.html'), entry('.index.html.storage.json'), entry('assets', true), entry('elsewhere', true, true)]
      : [entry('shot.png')]));
    expect(await listFiles('outputs/t')).toEqual(['assets/shot.png', 'index.html']);
  });

  it('tells a page and its supporting files from files that are each a result', () => {
    expect(isPageOutput(['app.js', 'index.html', 'style.css'])).toBe(true);
    expect(describeOutput(['app.js', 'index.html', 'style.css'])).toBe('Web page');
    expect(isPageOutput(['chart.png', 'report.md'])).toBe(false);
    expect(describeOutput(['chart.png', 'report.md', 'data.csv'])).toBe('chart.png and 2 more');
    expect(describeOutput(['report.md'])).toBe('report.md');
    // A page in a subfolder isn't the output's own.
    expect(isPageOutput(['site/index.html'])).toBe(false);
  });

  it('names a folder for the conversation it was made in', () => {
    const conversations = [{ id: '2026-12-23-2151-901e' }, { id: '2026-12-23-2151-901' }];
    expect(threadFor('2026-12-23-2151-901e-seattle-date-night-map', conversations)).toBe(conversations[0]);
    expect(threadFor('2026-12-23-2151-901e', conversations)).toBe(conversations[0]);
    expect(threadFor('demo-task', conversations)).toBeUndefined();
  });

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
    // The page is what the thread made: it stands out.
    expect(screen.getByText('index.html').closest('.file-chip')!.className).toContain('file-chip--page');
    expect(screen.getByText('a b.md').closest('.file-chip')!.className).toContain('file-chip--markdown');
  });

  it('are plain text where nothing can open them', () => {
    render(<MarkdownContent content={'[index.html](<vault:outputs/t/index.html>)'} />);
    expect(screen.getByText('index.html').closest('a')).toBeNull();
  });
});

const view = (props: Partial<React.ComponentProps<typeof OutputView>> = {}) => {
  const onSelectFile = vi.fn();
  const onOpenThread = vi.fn();
  const utils = render(
    <OutputView folder="outputs/site" onSelectFile={onSelectFile} onOpenThread={onOpenThread} {...props} />,
  );
  return { ...utils, onSelectFile, onOpenThread };
};

describe('OutputView', () => {
  it('shows a page as the output, its other files under a menu, and leads back to its thread', async () => {
    mockFolder();
    const { container, onSelectFile, onOpenThread } = view({ title: 'Tiny site', threadId: '2026-12-23-2151-901e' });
    await vi.waitFor(() => expect(container.querySelector('iframe')?.getAttribute('src')).toBe('/api/vault/raw/outputs/site/index.html'));
    expect(screen.getByRole('heading', { name: 'Tiny site' })).toBeTruthy();
    // No tabs: the scripts and styles aren't results of their own.
    expect(screen.queryByRole('radiogroup', { name: 'Files' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Files (3)' }));
    const items = await screen.findAllByRole('menuitem');
    expect(items.map(i => i.textContent)).toEqual(['app.js', 'index.htmlShowing', 'style.css']);
    fireEvent.click(items[0]);
    expect(onSelectFile).toHaveBeenCalledWith('outputs/site/app.js');

    expect(document.querySelector('.item-header-subtitle')!.textContent).toBe('Output of Tiny site');
    fireEvent.click(screen.getByRole('link', { name: 'Tiny site' }));
    expect(onOpenThread).toHaveBeenCalledWith('2026-12-23-2151-901e');
  });

  it('shows a page\'s file when asked, still under its page\'s menu', async () => {
    mockFolder();
    const { container } = view({ file: 'outputs/site/app.js' });
    await vi.waitFor(() => expect(container.querySelector('.files-code')).not.toBeNull());
    expect(readTextFile).toHaveBeenCalledWith('/outputs/site/app.js');
    expect(screen.getByRole('button', { name: 'Files (3)' })).toBeTruthy();
    // Named for its folder without a thread, and no way back to one.
    expect(screen.getByRole('heading', { name: 'site' })).toBeTruthy();
    expect(document.querySelector('.item-header-subtitle')).toBeNull();
  });

  it('gives each file a tab when there\'s no page', async () => {
    mockFolder();
    const { onSelectFile } = view({ folder: 'outputs/2026-12-20-1012-77aa-grocery-price-tracker' });
    const tabs = await screen.findByRole('radiogroup', { name: 'Files' });
    expect([...tabs.querySelectorAll('[role="radio"]')].map(b => b.textContent)).toEqual(['chart.png', 'prices.csv']);
    // Its picture is its main file.
    expect(screen.getByRole('radio', { name: 'chart.png' }).getAttribute('aria-checked')).toBe('true');
    expect(screen.queryByRole('button', { name: /^Files/ })).toBeNull();
    fireEvent.click(screen.getByRole('radio', { name: 'prices.csv' }));
    expect(onSelectFile).toHaveBeenCalledWith('outputs/2026-12-20-1012-77aa-grocery-price-tracker/prices.csv');
  });

  it('runs a page sandboxed and saves only what its own frame posts', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    vi.mocked(readDir).mockResolvedValue([entry('index.html')]);
    vi.mocked(stat).mockResolvedValue({ isDirectory: false, isFile: true, size: 1, mtime: null } as Awaited<ReturnType<typeof stat>>);
    const { container } = view({ folder: 'outputs/t' });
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
    vi.mocked(readDir).mockResolvedValue([entry('my page.html'), entry('notes.md')]);
    vi.mocked(stat).mockResolvedValue({ isDirectory: false, isFile: true, size: 1, mtime: null } as Awaited<ReturnType<typeof stat>>);
    view({ folder: 'outputs/t' });
    fireEvent.click(await screen.findByRole('button', { name: 'Open in browser' }));
    expect(openUrl).toHaveBeenCalledWith('/api/vault/raw/outputs/t/my%20page.html');
    cleanup();

    const { container } = view({ folder: 'outputs/t', file: 'outputs/t/notes.md' });
    await vi.waitFor(() => expect(container.querySelector('.files-doc')).not.toBeNull());
    expect(screen.queryByRole('button', { name: 'Open in browser' })).toBeNull();
  });
});
