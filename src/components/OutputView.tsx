import React, { useEffect, useRef, useState } from 'react';
import { readTextFile, stat, writeTextFile } from '@tauri-apps/plugin-fs';
import { openUrl } from '@tauri-apps/plugin-opener';
import { MenuTrigger } from 'react-aria-components';
import { ItemHeader } from './ItemHeader';
import { MarkdownContent } from './MarkdownContent';
import { AlloyMenu, Button, SegmentedControl } from './ui';
import { useIsMobile } from '../hooks/useIsMobile';
import {
  displayName,
  fileKind,
  formatSize,
  isPageOutput,
  listFiles,
  mainFile,
  storageJson,
  storagePath,
  vaultRawUrl,
  type FileKind,
} from '../services/vaultFiles';
import { KindIcon } from './FileKindIcon';
import './Outputs.css';

interface OutputViewProps {
  /** Its folder, `outputs/<task>`. */
  folder: string;
  /** The file to show, or the folder's main one. */
  file?: string;
  /** Its thread's title; the folder's words without one. */
  title?: string;
  /** The thread that made it, for the way back. */
  threadId?: string;
  onSelectFile: (path: string) => void;
  onOpenThread: (conversationId: string) => void;
  onBack?: () => void;
  canGoBack?: boolean;
}

interface Info {
  size: number;
  mtime: Date | null;
}

/**
 * What a VM thread made, in the main view like any item. A page is the
 * output, its scripts and styles under a Files menu; without one, each file
 * is a tab. Web pages run in a sandboxed frame, as an origin of their own
 * that can't reach Alloy, and what they keep in localStorage is saved beside
 * them.
 */
export const OutputView: React.FC<OutputViewProps> = ({
  folder, file, title, threadId, onSelectFile, onOpenThread, onBack, canGoBack,
}) => {
  const isMobile = useIsMobile();
  // Each tagged with what it was read for, so a new folder or file starts as loading.
  const [read, setRead] = useState<{ folder: string; files: string[] | 'missing' } | null>(null);
  const [stated, setStated] = useState<{ path: string; info: Info } | null>(null);

  useEffect(() => {
    let cancelled = false;
    listFiles(folder).then(
      files => { if (!cancelled) setRead({ folder, files }); },
      () => { if (!cancelled) setRead({ folder, files: 'missing' }); },
    );
    return () => { cancelled = true; };
  }, [folder]);

  const files = read?.folder === folder ? read.files : null;
  const list = Array.isArray(files) ? files : [];
  const linked = file?.startsWith(`${folder}/`) ? file.slice(folder.length + 1) : '';
  const current = list.includes(linked) ? linked : mainFile(list);
  const currentPath = current ? `${folder}/${current}` : undefined;

  useEffect(() => {
    if (!currentPath) return;
    let cancelled = false;
    stat(`/${currentPath}`).then(
      s => { if (!cancelled) setStated({ path: currentPath, info: { size: s.size, mtime: s.mtime } }); },
      () => { if (!cancelled) setStated({ path: currentPath, info: { size: 0, mtime: null } }); },
    );
    return () => { cancelled = true; };
  }, [currentPath]);

  const info = stated && stated.path === currentPath ? stated.info : null;
  const heading = title || displayName(folder.split('/').pop() || folder, true).title;
  const kind = currentPath ? fileKind(currentPath) : 'other';
  const openInBrowser = currentPath && kind === 'page' ? () => openUrl(vaultRawUrl(currentPath)) : undefined;
  const pageOutput = isPageOutput(list);
  const select = (f: string) => onSelectFile(`${folder}/${f}`);

  // A page's scripts, styles and data: there to read, not to show.
  const filesMenu = (placement: 'bottom end' | 'top end') => pageOutput && list.length > 1 && current && (
    <MenuTrigger>
      <Button variant="secondary" size={isMobile ? 'medium' : 'small'} aria-label={`Files (${list.length})`}>
        Files ({list.length}) <ChevronIcon />
      </Button>
      <AlloyMenu
        placement={placement}
        items={list.map(f => ({ id: f, label: f, detail: f === current ? 'Showing' : undefined }))}
        onAction={key => select(String(key))}
      />
    </MenuTrigger>
  );

  const subtitle = threadId ? (
    <span className="thread-subtitle">
      Output of{' '}
      <a href="#" className="thread-link" onClick={e => { e.preventDefault(); onOpenThread(threadId); }}>{heading}</a>
    </span>
  ) : undefined;

  return (
    <div className="files-view">
      <ItemHeader title={heading} subtitle={subtitle} onBack={onBack} canGoBack={canGoBack}>
        {!isMobile && filesMenu('bottom end')}
        {openInBrowser && !isMobile && (
          // Served as locked down as in the frame; what it saves there isn't kept.
          <Button variant="secondary" size="small" onPress={openInBrowser}>
            <ExternalIcon /> Open in browser
          </Button>
        )}
      </ItemHeader>
      {!pageOutput && list.length > 1 && current && (
        <div className="output-tabs">
          <SegmentedControl
            aria-label="Files"
            options={list.map(f => ({ id: f, label: f }))}
            value={current}
            onChange={select}
          />
        </div>
      )}
      <div className={`files-body files-body--${kind}`}>
        {files === null && <p className="files-status">Loading…</p>}
        {(files === 'missing' || (files !== null && list.length === 0)) && (
          <EmptyState kind="folder" title="No files">This thread's files aren't in your vault anymore.</EmptyState>
        )}
        {currentPath && info && <FilePreview key={currentPath} path={currentPath} info={info} />}
      </div>
      {isMobile && (openInBrowser || (pageOutput && list.length > 1)) && (
        // On a phone, in thumb's reach and out of the title's way.
        <footer className="output-actions">
          {openInBrowser && <Button variant="primary" onPress={openInBrowser}><ExternalIcon /> Open in browser</Button>}
          {filesMenu('top end')}
        </footer>
      )}
    </div>
  );
};

export const EmptyState: React.FC<{ kind: FileKind | 'folder'; title: string; children: React.ReactNode }> = ({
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

const ChevronIcon = () => (
  <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
    <path d="M6 9l6 6 6-6" />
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
      if (pending !== null) writeTextFile(`/${storagePath(path)}`, pending).catch(e => console.error('[OutputView] page data not saved:', e));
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
