import React, { useEffect, useMemo, useState } from 'react';
import { readDir } from '@tauri-apps/plugin-fs';
import { ItemHeader } from './ItemHeader';
import { KindIcon } from './FileKindIcon';
import { EmptyState } from './OutputViewer';
import { Button } from './ui';
import { formatRelativeDate } from '../utils/relativeDate';
import { displayName, fileKind, kindLabel, listFiles, mainFile, threadFor } from '../services/vaultFiles';
import type { Conversation } from '../types';
import './Outputs.css';

interface OutputsViewProps {
  /** To name each folder for its thread, and lead back to it. */
  conversations: Pick<Conversation, 'id' | 'title' | 'created'>[];
  /** Open a file, or a folder for its main file, in the viewer. */
  onOpen: (path: string) => void;
  onOpenThread: (conversationId: string) => void;
  onBack?: () => void;
  canGoBack?: boolean;
}

interface Output {
  folder: string;
  title: string;
  date?: Date;
  threadId?: string;
  files: string[] | null;
}

/** Past this many, a folder's other files are a count that opens the folder. */
const SHOWN_FILES = 6;

/** Everything VM threads made, a card per thread, newest first. */
export const OutputsView: React.FC<OutputsViewProps> = ({ conversations, onOpen, onOpenThread, onBack, canGoBack }) => {
  const [folders, setFolders] = useState<{ name: string; files: string[] | null }[] | null>(null);

  useEffect(() => {
    let cancelled = false;
    (async () => {
      let names: string[] = [];
      try {
        names = (await readDir('/outputs'))
          .filter(e => e.isDirectory && !e.isSymlink && e.name && !e.name.startsWith('.'))
          .map(e => e.name!);
      } catch {
        // No outputs folder yet: nothing made.
      }
      if (cancelled) return;
      setFolders(names.map(name => ({ name, files: null })));
      const lists = await Promise.all(names.map(name => listFiles(`outputs/${name}`).catch(() => [])));
      if (!cancelled) setFolders(names.map((name, i) => ({ name, files: lists[i] })));
    })();
    return () => { cancelled = true; };
  }, []);

  // Named for their threads, which can be renamed while this is open.
  const outputs = useMemo(() => folders?.map((f): Output => {
    const thread = threadFor(f.name, conversations);
    const named = displayName(f.name, true);
    return {
      folder: `outputs/${f.name}`,
      title: thread?.title || named.title,
      date: thread ? new Date(thread.created) : named.date,
      threadId: thread?.id,
      files: f.files,
    };
  }).sort((a, b) => (b.date?.getTime() ?? 0) - (a.date?.getTime() ?? 0) || a.title.localeCompare(b.title)) ?? null,
  [folders, conversations]);

  return (
    <div className="files-view">
      <ItemHeader
        title="Outputs"
        subtitle="What your VM threads made"
        onBack={onBack}
        canGoBack={canGoBack}
      />
      <div className="files-body">
        {outputs === null && <p className="files-status">Loading…</p>}
        {outputs?.length === 0 && (
          <EmptyState kind="folder" title="Nothing made yet">When a VM thread makes files, they show here.</EmptyState>
        )}
        {outputs && outputs.length > 0 && (
          <ul className="outputs-list" aria-label="Outputs">
            {outputs.map(o => (
              <OutputCard key={o.folder} output={o} onOpen={onOpen} onOpenThread={onOpenThread} />
            ))}
          </ul>
        )}
      </div>
    </div>
  );
};

const OutputCard: React.FC<{ output: Output; onOpen: (path: string) => void; onOpenThread: (id: string) => void }> = ({
  output, onOpen, onOpenThread,
}) => {
  const files = output.files ?? [];
  const main = mainFile(files);
  const others = files.filter(f => f !== main);
  return (
    <li className="outputs-card" aria-label={output.title}>
      <div className="outputs-card-head">
        <h3>{output.title}</h3>
        {output.date && <span className="outputs-card-date">{formatRelativeDate(output.date.getTime())}</span>}
        {output.threadId && (
          <Button variant="quiet" size="small" onPress={() => onOpenThread(output.threadId!)}>Open thread</Button>
        )}
      </div>
      {main && (
        <div className="outputs-card-files">
          <Button variant="surface" onPress={() => onOpen(`${output.folder}/${main}`)}>
            <KindIcon kind={fileKind(main)} />
            <span className="outputs-file-text">
              <span className="outputs-file-name">{main}</span>
              <span className="outputs-file-kind">{kindLabel(main)}</span>
            </span>
          </Button>
          {others.slice(0, SHOWN_FILES).map(f => (
            <Button key={f} variant="secondary" size="small" onPress={() => onOpen(`${output.folder}/${f}`)}>{f}</Button>
          ))}
          {others.length > SHOWN_FILES && (
            <Button variant="quiet" size="small" onPress={() => onOpen(output.folder)}>
              {others.length - SHOWN_FILES} more
            </Button>
          )}
        </div>
      )}
      {output.files?.length === 0 && <p className="outputs-card-empty">No files</p>}
    </li>
  );
};
