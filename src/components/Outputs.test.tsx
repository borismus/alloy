import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { readDir, readTextFile, stat, writeTextFile } from '@tauri-apps/plugin-fs';
import { openUrl } from '@tauri-apps/plugin-opener';
import { OutputViewer } from './OutputViewer';
import { OutputsView } from './OutputsView';
import { MarkdownContent } from './MarkdownContent';
import { FileOpenerContext } from '../contexts/FileOpenerContext';
import {
  displayName, fileKind, formatSize, kindLabel, listFiles, mainFile, outputFolderOf, storageJson, storagePath,
  threadFor, vaultRawUrl,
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
      default: return [];
    }
  });
  vi.mocked(stat).mockResolvedValue({ isDirectory: false, isFile: true, size: 2048, mtime: null } as Awaited<ReturnType<typeof stat>>);
}

const MAP = 'outputs/2026-12-23-2151-901e-seattle-date-night-map';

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

describe('OutputViewer', () => {
  it('shows the file it was opened on, among its folder\'s others', async () => {
    mockFolder();
    const onSelect = vi.fn();
    render(<OutputViewer path={`${MAP}/places.json`} title="Seattle date night map" sheet={false} onSelect={onSelect} onClose={vi.fn()} />);
    const files = await screen.findByRole('radiogroup', { name: 'Files' });
    expect([...files.querySelectorAll('button')].map(b => b.textContent)).toEqual(['assets/shot.png', 'index.html', 'places.json']);
    expect(await screen.findByText('places.json · 2.0 KB')).toBeTruthy();
    expect(screen.getByRole('heading', { name: 'Seattle date night map' })).toBeTruthy();
    fireEvent.click(screen.getByRole('radio', { name: 'index.html' }));
    expect(onSelect).toHaveBeenCalledWith(`${MAP}/index.html`);
  });

  it('opens a folder on its main file, its page', async () => {
    mockFolder();
    const { container } = render(<OutputViewer path={MAP} sheet={false} onSelect={vi.fn()} onClose={vi.fn()} />);
    await vi.waitFor(() => expect(container.querySelector('iframe')?.getAttribute('src')).toBe(`/api/vault/raw/${MAP}/index.html`));
    // Named for the folder when it isn't given its thread's title.
    expect(screen.getByRole('heading', { name: 'Seattle date night map' })).toBeTruthy();
  });

  it('runs a page sandboxed and saves only what its own frame posts', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    vi.mocked(readDir).mockResolvedValue([entry('index.html')]);
    vi.mocked(stat).mockResolvedValue({ isDirectory: false, isFile: true, size: 1, mtime: null } as Awaited<ReturnType<typeof stat>>);
    const { container } = render(<OutputViewer path="outputs/t/index.html" sheet={false} onSelect={vi.fn()} onClose={vi.fn()} />);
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
    render(<OutputViewer path="outputs/t/my page.html" sheet={false} onSelect={vi.fn()} onClose={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Open in browser' }));
    expect(openUrl).toHaveBeenCalledWith('/api/vault/raw/outputs/t/my%20page.html');
    cleanup();

    render(<OutputViewer path="outputs/t/notes.md" sheet={false} onSelect={vi.fn()} onClose={vi.fn()} />);
    await screen.findByText(/^notes\.md · /);
    expect(screen.queryByRole('button', { name: 'Open in browser' })).toBeNull();
  });

  it('on a phone, is a sheet that closes on a tap outside it and leads to all outputs', async () => {
    mockFolder();
    const onClose = vi.fn();
    const onAllOutputs = vi.fn();
    const { container } = render(
      <OutputViewer path={`${MAP}/index.html`} sheet onSelect={vi.fn()} onClose={onClose} onAllOutputs={onAllOutputs} />,
    );
    await screen.findByText('index.html · 2.0 KB');
    fireEvent.click(screen.getByRole('button', { name: 'All outputs' }));
    expect(onAllOutputs).toHaveBeenCalled();
    fireEvent.click(screen.getByText('index.html · 2.0 KB'));
    expect(onClose).not.toHaveBeenCalled();
    fireEvent.click(container.querySelector('.output-sheet-backdrop')!);
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});

describe('OutputsView', () => {
  it('lists what each VM thread made, newest first, named for its thread', async () => {
    mockFolder();
    const onOpen = vi.fn();
    const onOpenThread = vi.fn();
    const conversations = [
      { id: '2026-12-23-2151-901e', title: 'Date night map', created: '2026-12-23T21:51:00Z' },
      { id: '2026-12-20-1012-77aa', title: 'Grocery prices', created: '2026-12-20T10:12:00Z' },
    ];
    render(<OutputsView conversations={conversations} onOpen={onOpen} onOpenThread={onOpenThread} />);
    const list = await screen.findByRole('list', { name: 'Outputs' });
    expect([...list.querySelectorAll('h3')].map(h => h.textContent)).toEqual(['Date night map', 'Grocery prices', 'demo-task']);

    const map = screen.getByRole('listitem', { name: 'Date night map' });
    // Its page first, as what it made, then the rest.
    await vi.waitFor(() => expect(map.textContent).toContain('index.htmlWeb page'));
    expect([...map.querySelectorAll('.outputs-card-files button')].map(b => b.textContent)).toEqual([
      'index.htmlWeb page', 'assets/shot.png', 'places.json',
    ]);
    fireEvent.click(screen.getByText('places.json'));
    expect(onOpen).toHaveBeenCalledWith(`${MAP}/places.json`);
    fireEvent.click(map.querySelector('.outputs-card-head button')!);
    expect(onOpenThread).toHaveBeenCalledWith('2026-12-23-2151-901e');

    // A folder no thread is named for has no way back.
    expect(screen.getByRole('listitem', { name: 'demo-task' }).querySelector('.outputs-card-head button')).toBeNull();
  });

  it('says when nothing has been made yet', async () => {
    vi.mocked(readDir).mockRejectedValue(new Error('no outputs folder'));
    render(<OutputsView conversations={[]} onOpen={vi.fn()} onOpenThread={vi.fn()} />);
    expect(await screen.findByText('Nothing made yet')).toBeTruthy();
  });
});
