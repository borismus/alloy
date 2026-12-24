import React, { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { readDir, readTextFile, stat, writeTextFile } from '@tauri-apps/plugin-fs';
import { openUrl } from '@tauri-apps/plugin-opener';
import { ItemHeader } from './ItemHeader';
import { MarkdownContent } from './MarkdownContent';
import { Button, IconButton } from './ui';
import { useIsMobile } from '../hooks/useIsMobile';
import { formatRelativeDate } from '../utils/relativeDate';
import {
  displayName,
  fileKind,
  formatSize,
  isListed,
  kindLabel,
  storageJson,
  storagePath,
  vaultRawUrl,
  type FileKind,
} from '../services/vaultFiles';
import './FilesView.css';

interface FilesViewProps {
  /** A vault-relative path: '' for the vault itself, a folder, or a file. */
  path: string;
  onOpen: (path: string) => void;
  onBack?: () => void;
  canGoBack?: boolean;
}

interface Entry {
  name: string;
  isDirectory: boolean;
}

interface Info {
  size: number;
  mtime: Date | null;
}

type Loaded =
  | { kind: 'loading' }
  | { kind: 'missing' }
  | { kind: 'folder'; entries: Entry[] }
  | { kind: 'file'; info: Info };

/** Past this many entries, a folder lists names only: one stat each would be too many requests. */
const DETAILED_ENTRIES = 200;

const join = (dir: string, name: string) => (dir ? `${dir}/${name}` : name);

/** Folders first; within each, entries named for a conversation newest first, then the rest by name. */
function byFolderThenDate(a: Entry, b: Entry): number {
  if (a.isDirectory !== b.isDirectory) return a.isDirectory ? -1 : 1;
  const da = displayName(a.name, a.isDirectory).date?.getTime();
  const db = displayName(b.name, b.isDirectory).date?.getTime();
  if (da !== undefined || db !== undefined) {
    if (da === undefined) return 1;
    if (db === undefined) return -1;
    if (da !== db) return db - da;
  }
  return a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: 'base' });
}

/**
 * The vault's files: a folder list, and a viewer for one file. Web pages run
 * in a sandboxed frame, as an origin of their own that can't reach Alloy, and
 * what they keep in localStorage is saved beside them.
 */
export const FilesView: React.FC<FilesViewProps> = ({ path, onOpen, onBack, canGoBack }) => {
  const isMobile = useIsMobile();
  const [loaded, setLoaded] = useState<Loaded>({ kind: 'loading' });
  const [details, setDetails] = useState<Record<string, Info>>({});

  useEffect(() => {
    let cancelled = false;
    setLoaded({ kind: 'loading' });
    setDetails({});
    (async () => {
      try {
        const info = path ? await stat(`/${path}`) : { isDirectory: true, size: 0, mtime: null };
        if (!info.isDirectory) {
          if (!cancelled) setLoaded({ kind: 'file', info: { size: info.size, mtime: info.mtime } });
          return;
        }
        const entries = (await readDir(`/${path}`))
          .filter(e => e.name && !e.isSymlink && isListed(path, e.name))
          .map(e => ({ name: e.name!, isDirectory: e.isDirectory }))
          .sort(byFolderThenDate);
        if (cancelled) return;
        setLoaded({ kind: 'folder', entries });
        if (entries.length > DETAILED_ENTRIES) return;
        const found = await Promise.all(entries.map(async e => {
          try {
            const s = await stat(`/${join(path, e.name)}`);
            return [e.name, { size: s.size, mtime: s.mtime }] as const;
          } catch {
            return null;
          }
        }));
        if (!cancelled) setDetails(Object.fromEntries(found.filter(f => f !== null)));
      } catch {
        if (!cancelled) setLoaded({ kind: 'missing' });
      }
    })();
    return () => { cancelled = true; };
  }, [path]);

  const name = path.split('/').pop() || '';
  const isFile = loaded.kind === 'file';
  const title = path ? displayName(name, !isFile).title : 'Files';
  const isPage = isFile && fileKind(path) === 'page';

  let subtitle: string;
  if (!path) subtitle = 'Your vault';
  else if (loaded.kind === 'folder') subtitle = `${loaded.entries.length} item${loaded.entries.length === 1 ? '' : 's'}`;
  else if (loaded.kind === 'file') subtitle = fileSummary(path, loaded.info);
  else subtitle = '';

  return (
    <div className="files-view">
      <ItemHeader title={title} subtitle={subtitle} onBack={onBack} canGoBack={canGoBack}>
        {isPage && (
          // Served as locked down as in the frame; what it saves there isn't kept.
          isMobile ? (
            <IconButton label="Open in browser" onPress={() => openUrl(vaultRawUrl(path))} tooltipPlacement="bottom">
              <ExternalIcon />
            </IconButton>
          ) : (
            <Button variant="quiet" size="small" onPress={() => openUrl(vaultRawUrl(path))}>
              <ExternalIcon /> Open in browser
            </Button>
          )
        )}
      </ItemHeader>
      {path && <Breadcrumbs path={path} isFile={isFile} onOpen={onOpen} />}
      <div className={`files-body${isFile ? ` files-body--${fileKind(path)}` : ''}`}>
        {loaded.kind === 'loading' && <p className="files-status">Loading…</p>}
        {loaded.kind === 'missing' && (
          <EmptyState kind="other" title="Not found">This file or folder isn't in your vault anymore.</EmptyState>
        )}
        {loaded.kind === 'folder' && (
          loaded.entries.length === 0 ? (
            <EmptyState kind="folder" title="Empty folder">Nothing here yet.</EmptyState>
          ) : (
            <ul className="files-list" aria-label={`Files in ${path || 'your vault'}`}>
              {loaded.entries.map(entry => (
                <FileRow
                  key={entry.name}
                  entry={entry}
                  path={join(path, entry.name)}
                  info={details[entry.name]}
                  onOpen={onOpen}
                />
              ))}
            </ul>
          )
        )}
        {loaded.kind === 'file' && <FilePreview key={path} path={path} info={loaded.info} />}
      </div>
    </div>
  );
};

function fileSummary(path: string, info: Info | undefined): string {
  const parts = [kindLabel(path)];
  if (info) parts.push(formatSize(info.size));
  const date = displayName(path.split('/').pop() || '', false).date ?? info?.mtime;
  if (date) parts.push(formatRelativeDate(date.getTime()));
  return parts.join(' · ');
}

const FileRow: React.FC<{ entry: Entry; path: string; info?: Info; onOpen: (path: string) => void }> = ({
  entry, path, info, onOpen,
}) => {
  const { title, date } = displayName(entry.name, entry.isDirectory);
  let meta: string;
  if (entry.isDirectory) {
    const when = date ?? info?.mtime;
    meta = when ? formatRelativeDate(when.getTime()) : 'Folder';
  } else {
    meta = fileSummary(path, info);
  }
  return (
    <li className="files-row">
      <Button variant="quiet" onPress={() => onOpen(path)}>
        <KindIcon kind={entry.isDirectory ? 'folder' : fileKind(entry.name)} />
        <span className="files-row-text">
          <span className="files-row-name">{title}</span>
          <span className="files-row-meta">{meta}</span>
        </span>
        {entry.isDirectory && <ChevronIcon />}
      </Button>
    </li>
  );
};

/** Where this is in the vault, each folder on the way a step back up. */
const Breadcrumbs: React.FC<{ path: string; isFile: boolean; onOpen: (path: string) => void }> = ({
  path, isFile, onOpen,
}) => {
  const parts = path.split('/');
  const trail = useRef<HTMLElement>(null);
  const [scrolled, setScrolled] = useState(false);
  // A deep path scrolls so where you are stays in view; the cut-off start fades.
  useLayoutEffect(() => {
    const el = trail.current;
    if (!el) return;
    el.scrollLeft = el.scrollWidth;
    setScrolled(el.scrollLeft > 0);
  }, [path]);
  return (
    <div className="files-trail-bar">
      <nav
        className="files-trail"
        aria-label="Folder path"
        ref={trail}
        data-scrolled={scrolled || undefined}
        onScroll={e => setScrolled(e.currentTarget.scrollLeft > 0)}
      >
        <ol>
          <li>
            <Button variant="quiet" size="small" onPress={() => onOpen('')}>Files</Button>
          </li>
          {parts.map((part, i) => {
            const at = parts.slice(0, i + 1).join('/');
            const last = i === parts.length - 1;
            const label = last && isFile ? part : displayName(part, true).title;
            return (
              <li key={at}>
                <span className="files-trail-sep" aria-hidden="true">/</span>
                {last ? (
                  <span className="files-trail-current" aria-current="page">{label}</span>
                ) : (
                  <Button variant="quiet" size="small" onPress={() => onOpen(at)}>{label}</Button>
                )}
              </li>
            );
          })}
        </ol>
      </nav>
    </div>
  );
};

const EmptyState: React.FC<{ kind: FileKind | 'folder'; title: string; children: React.ReactNode }> = ({
  kind, title, children,
}) => (
  <div className="files-empty">
    <KindIcon kind={kind} large />
    <p className="files-empty-title">{title}</p>
    <p className="files-empty-text">{children}</p>
  </div>
);

const FilePreview: React.FC<{ path: string; info: Info }> = ({ path, info }) => {
  const kind = fileKind(path);
  const url = vaultRawUrl(path);
  const fileName = path.split('/').pop() || path;
  const [text, setText] = useState<string | null>(null);

  useEffect(() => {
    if (kind !== 'markdown' && kind !== 'text') return;
    let cancelled = false;
    readTextFile(`/${path}`).then(t => { if (!cancelled) setText(t); }, () => { if (!cancelled) setText(''); });
    return () => { cancelled = true; };
  }, [path, kind]);

  switch (kind) {
    case 'page':
      return <PageFrame path={path} url={url} />;
    case 'markdown':
      return text === null ? null : (
        <article className="files-doc">
          <MarkdownContent content={text} className="files-markdown" />
        </article>
      );
    case 'text':
      return text === null ? null : <pre className="files-code">{readable(path, text)}</pre>;
    case 'image':
      return (
        <figure className="files-figure">
          <img src={url} alt={fileName} />
        </figure>
      );
    case 'audio':
      return (
        <div className="files-media">
          <KindIcon kind="audio" large />
          <audio controls src={url} />
        </div>
      );
    case 'video':
      return (
        <figure className="files-figure">
          <video controls src={url} />
        </figure>
      );
    default:
      return (
        <EmptyState kind="other" title={fileName}>
          {formatSize(info.size)}. Alloy can't show this kind of file.{' '}
          <a href={url} download={fileName}>Download it</a>
        </EmptyState>
      );
  }
};

/** JSON indented, so a one-line file reads; anything else as it is. */
function readable(path: string, text: string): string {
  if (!path.toLowerCase().endsWith('.json')) return text;
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}

/** A file's kind as a glyph on a tinted tile. */
const KindIcon: React.FC<{ kind: FileKind | 'folder'; large?: boolean }> = ({ kind, large }) => (
  <span className={`files-icon files-icon--${kind}${large ? ' files-icon--large' : ''}`} aria-hidden="true">
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      {GLYPHS[kind]}
    </svg>
  </span>
);

const GLYPHS: Record<FileKind | 'folder', React.ReactNode> = {
  folder: <path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" />,
  page: (
    <>
      <rect x="3" y="4" width="18" height="16" rx="2" />
      <path d="M3 9h18M6.5 6.5h.01M9 6.5h.01" />
    </>
  ),
  markdown: (
    <>
      <path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z" />
      <path d="M14 3v5h5M9 13h6M9 17h4" />
    </>
  ),
  image: (
    <>
      <rect x="3" y="4" width="18" height="16" rx="2" />
      <circle cx="9" cy="9.5" r="1.5" />
      <path d="M21 16l-5-5-9 9" />
    </>
  ),
  audio: <path d="M9 18V6l11-2v12M9 18a3 3 0 1 1-6 0 3 3 0 0 1 6 0zm11-2a3 3 0 1 1-6 0 3 3 0 0 1 6 0z" />,
  video: (
    <>
      <rect x="3" y="5" width="13" height="14" rx="2" />
      <path d="M16 10l5-3v10l-5-3" />
    </>
  ),
  text: <path d="M8 8l-4 4 4 4M16 8l4 4-4 4M13.5 5l-3 14" />,
  other: (
    <>
      <path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z" />
      <path d="M14 3v5h5" />
    </>
  ),
};

const ChevronIcon = () => (
  <svg className="files-row-chevron" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
    <path d="M9 6l6 6-6 6" />
  </svg>
);

const ExternalIcon = () => (
  <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
    <path d="M14 4h6v6M20 4l-9 9M18 14v4a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4" />
  </svg>
);

/** A web page, sandboxed, saving what it keeps in localStorage beside it. */
const PageFrame: React.FC<{ path: string; url: string }> = ({ path, url }) => {
  const frame = useRef<HTMLIFrameElement>(null);

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    let pending: string | null = null;
    const save = () => {
      if (pending !== null) writeTextFile(`/${storagePath(path)}`, pending).catch(e => console.error('[FilesView] page data not saved:', e));
      pending = null;
    };
    const onMessage = (event: MessageEvent) => {
      // Only this page's own frame, and only its storage.
      if (event.source !== frame.current?.contentWindow) return;
      const json = storageJson((event.data as { alloyStorage?: unknown } | null)?.alloyStorage);
      if (json === null) return;
      pending = json;
      clearTimeout(timer);
      timer = setTimeout(save, 300);
    };
    window.addEventListener('message', onMessage);
    return () => {
      window.removeEventListener('message', onMessage);
      clearTimeout(timer);
      save();
    };
  }, [path]);

  return (
    <iframe
      ref={frame}
      className="files-frame"
      src={url}
      title={path.split('/').pop()}
      sandbox="allow-scripts allow-forms allow-popups allow-popups-to-escape-sandbox allow-modals allow-downloads"
      referrerPolicy="no-referrer"
    />
  );
};
