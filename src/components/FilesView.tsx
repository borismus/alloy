import React, { useEffect, useRef, useState } from 'react';
import { readDir, readTextFile, stat, writeTextFile } from '@tauri-apps/plugin-fs';
import { ItemHeader } from './ItemHeader';
import { MarkdownContent } from './MarkdownContent';
import { Button } from './ui';
import { fileKind, isListed, storageJson, storagePath, vaultRawUrl } from '../services/vaultFiles';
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

type Loaded =
  | { kind: 'loading' }
  | { kind: 'missing' }
  | { kind: 'folder'; entries: Entry[] }
  | { kind: 'file' };

const join = (dir: string, name: string) => (dir ? `${dir}/${name}` : name);
const parentOf = (path: string) => path.split('/').slice(0, -1).join('/');

/**
 * The vault's files: a folder list, and a viewer for one file. Web pages run
 * in a sandboxed frame, as an origin of their own that can't reach Alloy, and
 * what they keep in localStorage is saved beside them.
 */
export const FilesView: React.FC<FilesViewProps> = ({ path, onOpen, onBack, canGoBack }) => {
  const [loaded, setLoaded] = useState<Loaded>({ kind: 'loading' });

  useEffect(() => {
    let cancelled = false;
    setLoaded({ kind: 'loading' });
    (async () => {
      try {
        const info = path ? await stat(`/${path}`) : { isDirectory: true };
        if (!info.isDirectory) {
          if (!cancelled) setLoaded({ kind: 'file' });
          return;
        }
        const entries = (await readDir(`/${path}`))
          .filter(e => e.name && !e.isSymlink && isListed(path, e.name))
          .map(e => ({ name: e.name!, isDirectory: e.isDirectory }))
          .sort((a, b) => Number(b.isDirectory) - Number(a.isDirectory) || a.name.localeCompare(b.name));
        if (!cancelled) setLoaded({ kind: 'folder', entries });
      } catch {
        if (!cancelled) setLoaded({ kind: 'missing' });
      }
    })();
    return () => { cancelled = true; };
  }, [path]);

  const name = path.split('/').pop() || 'Files';
  return (
    <div className="files-view">
      <ItemHeader title={name} subtitle={path ? `/${parentOf(path)}` : 'Your vault'} onBack={onBack} canGoBack={canGoBack} />
      <div className="files-body">
        {path && (
          <div className="files-up">
            <Button variant="quiet" size="small" onPress={() => onOpen(parentOf(path))}>
              ↑ {parentOf(path) ? parentOf(path).split('/').pop() : 'Files'}
            </Button>
          </div>
        )}
        {loaded.kind === 'loading' && <p className="files-note">Loading…</p>}
        {loaded.kind === 'missing' && <p className="files-note">This file or folder doesn't exist.</p>}
        {loaded.kind === 'folder' && (
          loaded.entries.length === 0 ? <p className="files-note">This folder is empty.</p> : (
            <ul className="files-list" aria-label={`Files in ${path || "your vault"}`}>
              {loaded.entries.map(entry => (
                <li key={entry.name}>
                  <Button variant="quiet" onPress={() => onOpen(join(path, entry.name))}>
                    <span aria-hidden="true">{entry.isDirectory ? '📁' : '📄'}</span> {entry.name}
                  </Button>
                </li>
              ))}
            </ul>
          )
        )}
        {loaded.kind === 'file' && <FilePreview key={path} path={path} />}
      </div>
    </div>
  );
};

const FilePreview: React.FC<{ path: string }> = ({ path }) => {
  const kind = fileKind(path);
  const url = vaultRawUrl(path);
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
      return text === null ? null : <MarkdownContent content={text} className="files-markdown" />;
    case 'text':
      return text === null ? null : <pre className="files-text">{text}</pre>;
    case 'image':
      return <img className="files-image" src={url} alt={path.split('/').pop()} />;
    case 'audio':
      return <audio controls src={url} />;
    case 'video':
      return <video className="files-image" controls src={url} />;
    default:
      return (
        <p className="files-note">
          Alloy can't show this file. <a href={url} download={path.split('/').pop()}>Download it</a>
        </p>
      );
  }
};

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
