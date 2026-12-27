import React, { useState, useEffect, useRef, useCallback, useMemo } from 'react';
import { vaultService } from './services/vault';
import { loadSelectedItem } from './services/selectionStorage';
import { loadCachedModelCatalog, saveCachedModelCatalog } from './services/modelCatalogCache';
import { skillRegistry } from './services/skills';
import { useVaultWatcher } from './hooks/useVaultWatcher';
import { useIsMobile } from './hooks/useIsMobile';
import { useVisualViewport } from './hooks/useVisualViewport';
import { DebugOverlay } from './components/DebugOverlay';
import { useToasts } from './hooks/useToasts';
import { useNavigation } from './hooks/useNavigation';
import { useKeyboardShortcuts } from './hooks/useKeyboardShortcuts';
import { useStreamingContext, StreamingProvider } from './contexts/StreamingContext';
import { MessageQueueProvider } from './contexts/MessageQueueContext';
import { TaskProvider } from './contexts/TaskContext';
import { HeaderActionsProvider } from './contexts/HeaderActionsContext';
import { Conversation, Config, Message, ProviderType, ModelInfo, Attachment, NoteInfo, OutputInfo, TimelineFilter, TimelineItem, ScheduledTask } from './types';
import { useSendMessage } from './hooks/useSendMessage';
import { VaultSetup } from './components/VaultSetup';
import { ChatInterface, ChatInterfaceHandle } from './components/ChatInterface';
import { Sidebar, SidebarHandle } from './components/Sidebar';
import { Settings } from './components/Settings';
import { NoteViewer } from './components/NoteViewer';
import { OutputView } from './components/OutputView';
import { loadOutputs, outputFolderOf, threadFor } from './services/vaultFiles';
import { isVmThread } from './utils/vmThread';
import { effortAfterSwitch, resolveModelChoice, withEffort } from './utils/effort';
import { FileOpenerContext } from './contexts/FileOpenerContext';
import { FindInConversation, FindInConversationHandle } from './components/FindInConversation';
// MobileNewConversation removed - ChatInterface handles both new and existing conversations
import { UpdateChecker } from './components/UpdateChecker';
import { MemoryWarning } from './components/MemoryWarning';
import { isTauri } from './services/api';
import type { ExternalEditor } from './utils/openInEditor';
import { isSkillFile } from './utils/noteNames';
import { chooseDefaultChoice, providerLabel, type ProviderLocality } from './utils/models';
import { ProviderLocalityContext } from './contexts/ProviderLocalityContext';
import { modelSwitchDisclosure, type DisclosureReason } from './utils/privateContext';
import { AlloyDialog, Button } from './components/ui';
import {
  setDefaultPreference,
  toggleFavoritePreference,
  persistModelPreferencesOptimistically,
  type ModelPreferences,
} from './utils/modelPreferences';
import { reconnectToActiveSessions } from './services/server-streaming';
import { getEmbeddedApiBase, loadEmbeddedServerUrl, setEmbeddedVaultPath } from './services/tauri-bootstrap';
import { ContextMenuProvider } from './contexts/ContextMenuContext';
import { ContextMenu } from './components/ContextMenu';
import { ToastContainer } from './components/Toast';
import './App.css';

const TaskDetailView = React.lazy(() =>
  import('./components/TaskDetailView').then(module => ({ default: module.TaskDetailView }))
);

// Error boundary to catch render errors and prevent white screen
class ErrorBoundary extends React.Component<
  { children: React.ReactNode },
  { hasError: boolean; error: Error | null }
> {
  constructor(props: { children: React.ReactNode }) {
    super(props);
    this.state = { hasError: false, error: null };
  }

  static getDerivedStateFromError(error: Error) {
    return { hasError: true, error };
  }

  componentDidCatch(error: Error, errorInfo: React.ErrorInfo) {
    console.error('[ErrorBoundary] Uncaught render error:', error, errorInfo);
  }

  render() {
    if (this.state.hasError) {
      return (
        <div style={{ padding: 'var(--space-8)', textAlign: 'center', fontFamily: 'var(--font-ui)', color: 'var(--color-text)' }}>
          <h1 style={{ fontSize: 'var(--text-xl)', marginBottom: 'var(--space-2)' }}>Something went wrong</h1>
          <p style={{ color: 'var(--color-text-muted)', marginBottom: 'var(--space-4)', fontSize: 'var(--text-md)' }}>
            {this.state.error?.message || 'An unexpected error occurred.'}
          </p>
          <Button variant="secondary" onPress={() => window.location.reload()}>
            Reload
          </Button>
        </div>
      );
    }
    return this.props.children;
  }
}


/**
 * True when an error came from `fetch` failing to reach the server (rather
 * than the server returning a 4xx/5xx). Used to distinguish "backend down"
 * from "vault is broken" in init so we can show the right UI.
 */
function isBackendUnreachable(err: unknown): boolean {
  if (err instanceof TypeError) return true;
  if (err instanceof Error) {
    const msg = err.message.toLowerCase();
    return msg.includes('failed to fetch')
      || msg.includes('networkerror')
      || msg.includes('load failed')
      || msg.includes('econnrefused');
  }
  return false;
}

async function fetchProviderLocalities(): Promise<ProviderLocality[]> {
  const res = await fetch(`${getEmbeddedApiBase()}/api/providers`);
  if (!res.ok) throw new Error(`Provider list failed: HTTP ${res.status}`);
  return res.json();
}

async function fetchAvailableModelList(): Promise<ModelInfo[]> {
  const res = await fetch(`${getEmbeddedApiBase()}/api/models`);
  if (!res.ok) throw new Error(`Model discovery failed: HTTP ${res.status}`);
  return res.json();
}

function modelListsMatch(a: ModelInfo[], b: ModelInfo[]): boolean {
  if (a.length !== b.length) return false;
  return a.every((model, index) => {
    const other = b[index];
    return model.key === other.key
      && model.name === other.name
      && model.provider === other.provider
      && model.local === other.local
      && model.contextWindow === other.contextWindow
      && model.contextWindowSource === other.contextWindowSource
      && model.supportsImages === other.supportsImages
      && model.supportsPdfs === other.supportsPdfs
      && model.maxPdfBytes === other.maxPdfBytes;
  });
}

/**
 * Merge freshly-read metadata summaries into the in-memory list after a resync.
 *
 * Summaries carry `messages: []` / `messagesLoaded: false`, so assigning them
 * wholesale would blank whichever conversation is currently open — and the lazy
 * re-load effect is keyed on `conversations.length`, which a resync usually
 * doesn't change, so nothing would fetch the messages back. Keep already-loaded
 * bodies, and drop them only when `updated` shows the file changed on disk (the
 * open conversation is re-hydrated explicitly by the caller in that case).
 */
export function mergeConversationSummaries(
  current: Conversation[],
  summaries: Conversation[],
): Conversation[] {
  const byId = new Map(current.map(c => [c.id, c]));
  const merged = summaries.map(summary => {
    const existing = byId.get(summary.id);
    if (!existing || existing.messagesLoaded === false) return summary;
    if (existing.updated !== summary.updated) return summary; // changed on disk
    // Reuse the existing object when nothing meaningful differs, so React and
    // any memoized rows can skip it. A resync usually finds NOTHING changed, and
    // it runs on every window focus.
    if (
      existing.title === summary.title &&
      existing.model === summary.model &&
      existing.created === summary.created &&
      // A conversation can be marked private by the backend mid-session, which
      // does not move `updated`. Without this the stale object survives and the
      // switch warning never arms for the turn that earned it.
      existing.private === summary.private
    ) {
      return existing;
    }
    return { ...summary, messages: existing.messages, messagesLoaded: true };
  });
  // Preserve the array identity too when every entry is unchanged, so the
  // downstream timeline effect doesn't rebuild.
  return merged.length === current.length && merged.every((c, i) => c === current[i])
    ? current
    : merged;
}

/**
 * Keep `current` when the freshly-read list is equivalent, comparing only the
 * fields that would change what's rendered. A resync fires on every focus and
 * almost always finds nothing new; replacing the array regardless rebuilt the
 * timeline and re-rendered every sidebar row, which reads as the app randomly
 * refreshing itself.
 */
function keepIfUnchanged<T>(current: T[], next: T[], signature: (item: T) => string): T[] {
  if (current.length !== next.length) return next;
  for (let i = 0; i < current.length; i++) {
    if (signature(current[i]) !== signature(next[i])) return next;
  }
  return current;
}

const taskSignature = (t: ScheduledTask) =>
  `${t.id}|${t.updated}|${t.enabled}|${t.lastRunAt ?? ''}|${t.lastDeliveredAt ?? ''}`;

// `lastModified` covers body edits; the rest are the fields the sidebar renders.
const noteSignature = (n: NoteInfo) =>
  `${n.filename}|${n.lastModified}`;

/**
 * Merge a disk-loaded conversation with the in-memory copy, re-appending any
 * trailing in-memory USER messages whose ids aren't on disk yet. Guards against
 * a watcher reload wiping an optimistic (queued) user message that hasn't been
 * persisted when the reload fires. Assistant messages stay disk-authoritative.
 */
function preserveOptimisticUserMessages(disk: Conversation, mem: Conversation | null | undefined): Conversation {
  if (!mem) return disk;
  const diskIds = new Set(disk.messages.map(m => m.id).filter(Boolean));
  const extras = mem.messages.filter(m => m.id && !diskIds.has(m.id) && m.role === 'user');
  if (extras.length === 0) return disk;
  return { ...disk, messages: [...disk.messages, ...extras] };
}

function AppContent() {
  useVisualViewport();
  const [config, setConfig] = useState<Config | null>(null);
  const [conversations, setConversations] = useState<Conversation[]>([]);
  // Mirror of `conversations` for stale-free reads in async loaders/callbacks.
  const conversationsRef = useRef<Conversation[]>([]);
  conversationsRef.current = conversations;
  const [tasks, setTasks] = useState<ScheduledTask[]>([]);
  const [isLoading, setIsLoading] = useState(true);
  // Set when the backend is unreachable on init (vs. real config errors). We
  // keep the saved vaultPath in localStorage so a retry / page reload works
  // the moment the backend comes back, instead of dumping the user to vault
  // setup like a fresh install.
  // Startup failure surfaced instead of the setup screen. Carries its own title
  // because these are not all "backend unreachable" — a vault that can't be
  // opened needs to say so, and say why.
  const [initError, setInitError] = useState<{ title: string; detail: string } | null>(null);
  const [showSettings, setShowSettings] = useState(false);
  const [availableModels, setAvailableModels] = useState<ModelInfo[]>([]);
  const [providerLocalities, setProviderLocalities] = useState<ProviderLocality[]>([]);
  // Model the user picked for a conversation whose contents haven't reached that
  // provider yet, pending their confirmation that sending them is intended.
  const [pendingModelSwitch, setPendingModelSwitch] = useState<
    { model: string; reason: DisclosureReason } | null
  >(null);
  const [notes, setNotes] = useState<NoteInfo[]>([]);
  const [skillNotes, setSkillNotes] = useState<NoteInfo[]>([]);
  const [timelineFilter, setTimelineFilter] = useState<TimelineFilter>('all');
  const [timelineItems, setTimelineItems] = useState<TimelineItem[]>([]);

  // Navigation state (selectedItem, back/forward, persisted selection)
  const { selectedItem, setSelectedItem, navigateTo, goBack: goBackRaw, canGoBack } = useNavigation();
  const goBack = useCallback(() => goBackRaw(setNoteContent, () => setDraftConversation(null)), [goBackRaw]);
  // Mirror for stale-free reads inside stable callbacks (e.g. the vault resync).
  const selectedItemRef = useRef(selectedItem);
  selectedItemRef.current = selectedItem;

  // Cached note content (loaded on demand when note is selected)
  const [noteContent, setNoteContent] = useState<string | null>(null);
  // Transient conversation state for new/unsaved conversations
  const [draftConversation, setDraftConversation] = useState<Conversation | null>(null);
  // Memory content and size for system prompt injection
  const [memory, setMemory] = useState<{ content: string; sizeBytes: number } | null>(null);
  // Toast notifications
  const { toasts, showToast, dismissToast } = useToasts();

  // Derive selected items from lists based on selectedItem
  const currentConversation = selectedItem?.type === 'conversation'
    ? (draftConversation?.id === selectedItem.id ? draftConversation : conversations.find(c => c.id === selectedItem.id)) ?? null
    : null;
  const parentTitle = currentConversation?.parentId
    ? conversations.find(c => c.id === currentConversation.parentId)?.title
    : undefined;
  const selectedTask = selectedItem?.type === 'task'
    ? tasks.find(t => t.id === selectedItem.id) ?? null
    : null;
  // The task list carries each task's newest result only; its page shows them
  // all, so an opened task is swapped for the whole file.
  const trimmedTaskId = selectedTask?.messagesTrimmed ? selectedTask.id : null;
  useEffect(() => {
    if (!trimmedTaskId) return;
    let current = true;
    void vaultService.loadTask(trimmedTaskId).then(full => {
      if (current && full) setTasks(prev => prev.map(t => (t.id === full.id ? full : t)));
    });
    return () => { current = false; };
  }, [trimmedTaskId]);
  const selectedNote = selectedItem?.type === 'note' && noteContent !== null
    ? { filename: selectedItem.id, content: noteContent }
    : null;

  // Mobile navigation state
  const isMobile = useIsMobile();
  type MobileView = 'list' | 'conversation';
  const [mobileView, setMobileView] = useState<MobileView>(() =>
    // Restore the mobile view alongside the selection itself. Both read the same
    // persisted value, so they can't disagree about what was open.
    loadSelectedItem() ? 'conversation' : 'list'
  );

  // Message ID to scroll to after navigating to a conversation (for provenance links)
  const [pendingScrollToMessageId, setPendingScrollToMessageId] = useState<string | null>(null);
  const chatInterfaceRef = useRef<ChatInterfaceHandle>(null);
  const sidebarRef = useRef<SidebarHandle>(null);
  const mainPanelRef = useRef<HTMLDivElement>(null);
  const findRef = useRef<FindInConversationHandle>(null);
  const [showFind, setShowFind] = useState(false);
  const {
    startStreaming, updateStreamingContent,
    setStreamingThinkingState, updateStreamingThinking, finishStreamingThinking,
    completeStreaming, stopStreaming,
    getStreamingConversationIds, getUnreadConversationIds, markAsRead, addToolUse,
    startSubagents, updateSubagentContent, addSubagentToolUse, completeSubagent,
  } = useStreamingContext();

  // A background thread runs on the server with no stream of this client's
  // own. Attach to it, as on reload, so it shows as running and Stop works.
  const attachToRunningThread = useCallback((conversation: Conversation) => {
    if (conversation.threadStatus !== 'running') return;
    if (getStreamingConversationIds().includes(conversation.id)) return;
    reconnectToActiveSessions({
      startStreaming,
      updateStreamingContent,
      setStreamingThinkingState,
      updateStreamingThinking,
      finishStreamingThinking,
      completeStreaming,
      stopStreaming,
    }, conversation.id).catch(e => console.error('Failed to attach to a running thread:', e));
  }, [
    getStreamingConversationIds, startStreaming, updateStreamingContent, setStreamingThinkingState,
    updateStreamingThinking, finishStreamingThinking, completeStreaming, stopStreaming,
  ]);

  // Vault watcher callbacks
  const handleConversationAdded = useCallback(async (id: string) => {
    // Don't resurrect files left by the removed background-mode feature.
    if (id === '_background' || id.startsWith('_background-')) return;
    const newConv = await vaultService.loadConversation(id);
    if (newConv) {
      attachToRunningThread(newConv);
      setConversations(prev => {
        // Avoid duplicates
        if (prev.some(c => c.id === id)) return prev;
        return [newConv, ...prev].sort((a, b) =>
          new Date(b.updated || b.created).getTime() - new Date(a.updated || a.created).getTime()
        );
      });
    }
  }, [attachToRunningThread]);

  const handleConversationRemoved = useCallback(async (id: string) => {
    // A title-change rename arrives from the watcher as remove(old file) +
    // create(new file) with the SAME core id (the slug after the id differs).
    // This happens on a new conversation's first reply, when the generated
    // title replaces the fallback title. If a file for this id still exists,
    // it was renamed, not deleted — don't drop it or clear the selection.
    if (await vaultService.getConversationFilePath(id)) {
      return;
    }
    setConversations(prev => prev.filter(c => c.id !== id));
    // Clear selection if removed conversation was selected
    if (selectedItem?.type === 'conversation' && selectedItem.id === id) {
      setSelectedItem(null);
    }
    setDraftConversation(prev => prev?.id === id ? null : prev);
  }, [selectedItem]);

  const handleConversationModified = useCallback(async (id: string) => {
    const updated = await vaultService.loadConversation(id);
    if (!updated) return;
    // A new file can surface as a modify (see below).
    attachToRunningThread(updated);

    // A watcher reload can arrive mid-send (e.g. the backend just persisted the
    // previous turn's reply) while an optimistic user message — like a queued
    // message that just started sending — isn't on disk yet. Re-append those
    // trailing in-memory user messages so the reload doesn't make them vanish
    // until the reply lands.
    //
    // Upsert, not just map: an externally-created file can surface as a `modify`
    // (macOS/FSEvents often coalesces create+write into one modify), so insert
    // it if we haven't seen this id yet rather than dropping it until restart.
    setConversations(prev =>
      prev.some(c => c.id === id)
        ? prev.map(c => c.id === id ? preserveOptimisticUserMessages(updated, c) : c)
        : [updated, ...prev].sort((a, b) =>
            new Date(b.updated || b.created).getTime() - new Date(a.updated || a.created).getTime()
          )
    );
    // currentConversation is derived from conversations, so no need to update separately
    // But if it's a draft conversation, update that too
    setDraftConversation(prev => prev?.id === id ? preserveOptimisticUserMessages(updated, prev) : prev);
  }, [attachToRunningThread]);

  // Lazy-load a conversation's full message bodies on open. The startup list
  // holds metadata-only summaries (messagesLoaded === false); the first time one
  // is viewed we fetch its YAML and swap it into place, then keep it cached.
  const ensureConversationLoaded = useCallback(async (id: string) => {
    const existing = conversationsRef.current.find(c => c.id === id);
    if (existing && existing.messagesLoaded !== false) return; // already full
    const full = await vaultService.loadConversation(id);
    if (!full) return;
    const loaded: Conversation = { ...full, messagesLoaded: true };
    setConversations(prev =>
      prev.some(c => c.id === id) ? prev.map(c => c.id === id ? loaded : c) : prev
    );
  }, []);

  // Load the open conversation's messages when it's selected, and again once the
  // summary list first arrives (covers a selection restored before load).
  useEffect(() => {
    if (selectedItem?.type === 'conversation') {
      ensureConversationLoaded(selectedItem.id);
    }
  }, [selectedItem, conversations.length, ensureConversationLoaded]);

  // Use ref to avoid circular dependency with loadVault
  const loadVaultRef = useRef<((path: string) => Promise<void>) | null>(null);

  const handleConfigChanged = useCallback(async () => {
    const vaultPath = vaultService.getVaultPath();
    if (!vaultPath || !loadVaultRef.current) return;
    // A file that can't be read yet (a typo, a sync mid-write) is not a reason
    // to act: the server stays on its last good config, and loadVault would take
    // the null as "no vault here" and forget the saved path.
    try {
      if (!(await vaultService.loadConfig())) return;
    } catch (error) {
      showToast(error instanceof Error ? error.message : 'Could not read config.yaml', 'error');
      return;
    }
    await loadVaultRef.current(vaultPath);
  }, [showToast]);

  const vaultPath = vaultService.getVaultPath();

  // Note watcher callbacks - reload full list to maintain sort order and skill detection
  const handleNoteChanged = useCallback(async () => {
    const loadedNotes = await vaultService.loadNotes();
    setNotes(loadedNotes);
  }, []);

  // Handle note modification - refresh selected note content if it's the one being viewed
  const handleNoteModified = useCallback(async (filename: string) => {
    // Reload the notes list
    const loadedNotes = await vaultService.loadNotes();
    setNotes(loadedNotes);

    // Refresh memory if memory.md was modified
    if (filename === 'memory.md') {
      const loadedMemory = await vaultService.loadMemory();
      setMemory(loadedMemory);
    }

    // If the modified note is currently selected, refresh its content
    if (selectedItem?.type === 'note' && selectedItem.id === filename) {
      vaultService.readNote(filename).then(content => {
        if (content !== null) setNoteContent(content);
      }).catch(error => {
        console.error('Failed to refresh note content:', error);
      });
    }
  }, [selectedItem]);

  // Task watcher callbacks
  const handleTaskAdded = useCallback(async (id: string) => {
    const newTask = await vaultService.loadTask(id);
    if (newTask) {
      setTasks(prev => {
        // Avoid duplicates
        if (prev.some(t => t.id === id)) return prev;
        return [newTask, ...prev].sort((a, b) =>
          new Date(b.updated || b.created).getTime() - new Date(a.updated || a.created).getTime()
        );
      });
    }
  }, []);

  const handleTaskRemoved = useCallback((id: string) => {
    setTasks(prev => prev.filter(t => t.id !== id));
  }, []);

  const handleTaskModified = useCallback(async (id: string) => {
    const updated = await vaultService.loadTask(id);
    if (!updated) return;
    // Upsert, not just map: an externally-created task file can surface as a
    // `modify` (macOS coalesces create+write), so insert it if unseen rather
    // than dropping it until restart.
    setTasks(prev =>
      prev.some(t => t.id === id)
        ? prev.map(t => t.id === id ? updated : t)
        : [updated, ...prev].sort((a, b) =>
            new Date(b.updated || b.created).getTime() - new Date(a.updated || a.created).getTime()
          )
    );
  }, []);

  // Re-read the vault after a watcher gap. Live events are not replayed, so a
  // dropped socket (routine on mobile: screen lock, app switch) silently loses
  // every change made while it was down until a manual reload.
  // Skills come from one request: the registry the system prompt and slash
  // menu are built from, their timeline entries, and the open skill if one is
  // showing. The server keeps its own registry current from the same watcher.
  const refreshSkills = useCallback(async () => {
    const skills = await vaultService.loadSkills();
    await skillRegistry.loadSkillFiles(skills.files);
    setSkillNotes(prev => keepIfUnchanged(prev, skills.notes, noteSignature));
    const open = selectedItemRef.current;
    if (open?.type === 'note' && isSkillFile(open.id)) {
      const content = await vaultService.readNote(open.id);
      if (content !== null) setNoteContent(content);
    }
  }, []);

  const handleResync = useCallback(async () => {
    // The loaders already no-op when no vault path is set, so no guard needed.
    try {
      const [summaries, loadedTasks, loadedNotes] = await Promise.all([
        vaultService.loadConversationSummaries(),
        vaultService.loadTasks(),
        vaultService.loadNotes(),
        refreshSkills(),
      ]);

      const openId = selectedItemRef.current?.type === 'conversation'
        ? selectedItemRef.current.id
        : null;
      const previous = conversationsRef.current;
      const wasHydrated = openId
        ? previous.find(c => c.id === openId)?.messagesLoaded !== false
        : false;

      // Each of these keeps the existing array when nothing changed. Without
      // that, a focus-triggered resync replaced all three, rebuilt the timeline
      // and re-rendered the whole sidebar — a visible refresh every time the
      // window regained focus.
      setConversations(prev => mergeConversationSummaries(prev, summaries));
      setTasks(prev => keepIfUnchanged(prev, loadedTasks, taskSignature));
      setNotes(prev => keepIfUnchanged(prev, loadedNotes, noteSignature));

      // If the open conversation changed on disk during the gap, the merge drops
      // its stale bodies. Re-hydrate explicitly: the lazy-load effect keys on
      // `conversations.length`, which a resync usually leaves unchanged.
      if (openId && wasHydrated) {
        const fresh = summaries.find(c => c.id === openId);
        const stale = previous.find(c => c.id === openId);
        if (fresh && stale && fresh.updated !== stale.updated) {
          await handleConversationModified(openId);
        }
      }
    } catch (error) {
      console.warn('[App] vault resync failed (non-fatal):', error);
    }
  }, [handleConversationModified, refreshSkills]);

  // memory.md changes outside the app (an accepted memory proposal, an edit in
  // Obsidian, a sync) must refresh the in-memory copy the system prompt uses,
  // not just the notes list. The watcher reports them separately from notes.
  const handleMemoryChanged = useCallback(() => {
    void handleNoteModified('memory.md');
  }, [handleNoteModified]);

  // A skill edited anywhere (Obsidian, a sync, an accepted proposal). One save
  // fires several events, so coalesce them into one re-read.
  const skillsReloadTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const handleSkillsChanged = useCallback(() => {
    if (skillsReloadTimer.current) clearTimeout(skillsReloadTimer.current);
    skillsReloadTimer.current = setTimeout(() => {
      skillsReloadTimer.current = null;
      refreshSkills().catch(error => console.warn('[App] skill reload failed (non-fatal):', error));
    }, 300);
  }, [refreshSkills]);

  const { markSelfWrite } = useVaultWatcher(
    {
      vaultPath,
      enabled: !!vaultPath,
    },
    {
      onResync: handleResync,
      onConversationAdded: handleConversationAdded,
      onConversationRemoved: handleConversationRemoved,
      onConversationModified: handleConversationModified,
      onConfigChanged: handleConfigChanged,
      onNoteAdded: handleNoteChanged,
      onNoteRemoved: handleNoteChanged,
      onNoteModified: handleNoteModified,
      onMemoryChanged: handleMemoryChanged,
      onTaskAdded: handleTaskAdded,
      onTaskRemoved: handleTaskRemoved,
      onTaskModified: handleTaskModified,
      onSkillsChanged: handleSkillsChanged,
    }
  );

  // Where "Edit" actions open vault files (Obsidian for markdown, else system).
  const externalEditor: ExternalEditor = config?.externalEditor ?? 'obsidian';

  // Persist an AI-assisted note edit and refresh the in-app view. markSelfWrite
  // suppresses the watcher's own reload so we control the update.
  const handleSaveNoteEdit = useCallback(async (filename: string, content: string) => {
    const absPath = await vaultService.getNoteFilePath(filename);
    if (absPath) markSelfWrite(absPath);
    await vaultService.writeNote(filename, content);
    setNoteContent(content);
    const loadedNotes = await vaultService.loadNotes();
    setNotes(loadedNotes);
    if (filename === 'memory.md') {
      const loadedMemory = await vaultService.loadMemory();
      setMemory(loadedMemory);
    }
    // markSelfWrite hides this save from the watcher, so reload skills here.
    if (isSkillFile(filename)) await refreshSkills();
  }, [markSelfWrite, refreshSkills]);

  // Persist the external-editor preference (comment-preserving), optimistic.
  const handleSetExternalEditor = useCallback(async (value: ExternalEditor) => {
    const prev = config?.externalEditor;
    setConfig(c => c ? { ...c, externalEditor: value } : c);
    try {
      const vaultPathForSave = vaultService.getVaultPath();
      if (vaultPathForSave) markSelfWrite(`${vaultPathForSave}/config.yaml`);
      await vaultService.updateConfigValue('externalEditor', value);
    } catch (e) {
      console.error('Failed to persist externalEditor:', e);
      setConfig(c => c ? { ...c, externalEditor: prev } : c);
    }
  }, [config?.externalEditor, markSelfWrite]);

  // Extracted hook: handles message sending, streaming, saving, error recovery
  const { handleSendMessage, handleSaveAttachment, handleLoadImageAsBase64 } = useSendMessage({
    config, memory, markSelfWrite, showToast, chatInterfaceRef,
    setDraftConversation, setConversations,
    setStreamingThinkingState, updateStreamingThinking, finishStreamingThinking,
    addToolUse, startSubagents, updateSubagentContent, addSubagentToolUse, completeSubagent,
  });

  useEffect(() => {
    const initializeApp = async () => {
      try {
        const savedVaultPath = localStorage.getItem('vaultPath');

        // Phase 2: inside Tauri, ask the embedded server for its URL and
        // bind it to the saved vault path BEFORE any HTTP calls happen.
        // First launch: server has no URL yet; once the user picks a vault
        // via the setup screen, setEmbeddedVaultPath bootstraps the server.
        if (isTauri()) {
          if (savedVaultPath) {
            await setEmbeddedVaultPath(savedVaultPath);
          } else {
            await loadEmbeddedServerUrl();
          }
        }

        if (savedVaultPath) {
          await loadVault(savedVaultPath);
        } else if (!isTauri()) {
          // Browser hitting alloy-serve: server has its own VAULT_PATH from
          // --vault flag; just load it.
          await loadVault('/');
        } else {
          setIsLoading(false);
        }
      } catch (error) {
        console.error('Error initializing app:', error);
        if (isBackendUnreachable(error)) {
          // /api fetch failed (likely ECONNREFUSED via vite proxy because the
          // embedded server isn't on :3001). Don't clear vaultPath — the user
          // didn't pick a bad vault, the backend is just down.
          setInitError({
            title: 'Backend unreachable',
            detail:
              'Could not reach the Alloy backend. If this is a dev session, make sure `tauri dev` is running; ' +
              'if you opened the app from another device via Tailscale, the desktop needs "Share on Network" enabled.',
          });
        } else {
          // Keep the saved vault: this failure says nothing about whether the
          // path is still good.
          setInitError({
            title: "Alloy couldn't start",
            detail: error instanceof Error ? error.message : String(error),
          });
        }
        setIsLoading(false);
      }
    };

    initializeApp();
  }, []);

  // Re-check model discovery while the app is active. This matters most for
  // LAN providers such as oMLX: the endpoint may have been unreachable at
  // startup and become available after a Wi-Fi/network change. The backend
  // caches complete discovery for an hour, but deliberately leaves partial
  // results uncached, so an unavailable provider is retried on these checks.
  useEffect(() => {
    if (!config) return;

    let disposed = false;
    let inFlight = false;
    const refreshModels = async () => {
      if (disposed || inFlight || document.visibilityState === 'hidden') return;
      inFlight = true;
      try {
        const discovered = await fetchAvailableModelList();
        if (!disposed) {
          const vaultPath = vaultService.getVaultPath();
          if (vaultPath && discovered.length > 0) {
            saveCachedModelCatalog(vaultPath, discovered);
          }
          setAvailableModels(current => {
            // An empty catalog means discovery failed for every provider (the
            // endpoint answers 200 with []), not that the user removed their
            // providers. Keep the last known-good list rather than blanking the
            // model picker on a transient failure.
            if (discovered.length === 0 && current.length > 0) {
              console.warn('[App] /api/models returned an empty catalog; keeping the previous models');
              return current;
            }
            return modelListsMatch(current, discovered) ? current : discovered;
          });
        }
      } catch (error) {
        console.warn('[App] periodic /api/models fetch failed (non-fatal):', error);
      } finally {
        inFlight = false;
      }
    };

    const interval = window.setInterval(refreshModels, 5 * 60 * 1000);
    const onVisibilityChange = () => {
      if (document.visibilityState === 'visible') void refreshModels();
    };
    const onFocus = () => void refreshModels();
    const onOnline = () => void refreshModels();

    document.addEventListener('visibilitychange', onVisibilityChange);
    window.addEventListener('focus', onFocus);
    window.addEventListener('online', onOnline);
    return () => {
      disposed = true;
      window.clearInterval(interval);
      document.removeEventListener('visibilitychange', onVisibilityChange);
      window.removeEventListener('focus', onFocus);
      window.removeEventListener('online', onOnline);
    };
  }, [config]);

  // What VM threads made: read again whenever one of them has a new turn,
  // which is when its files change.
  const [outputs, setOutputs] = useState<OutputInfo[]>([]);
  const vmTurns = useMemo(
    () => conversations.filter(isVmThread).map(c => `${c.id}@${c.updated}`).join(),
    [conversations],
  );
  useEffect(() => {
    let current = true;
    loadOutputs().then(found => { if (current) setOutputs(found); }, () => {});
    return () => { current = false; };
  }, [vmTurns]);

  // Build unified timeline whenever data changes
  useEffect(() => {
    setTimelineItems(vaultService.buildTimeline(conversations, [...notes, ...skillNotes], tasks, outputs));
  }, [conversations, notes, skillNotes, tasks, outputs]);

  // Compute selected item ID for sidebar highlighting
  const selectedItemId = selectedItem?.id ?? null;

  // On a phone, Back from an output opened from a file chip returns to the
  // thread; from one opened in the list, to the list.
  const [chipOutput, setChipOutput] = useState<string | null>(null);

  // Handle selecting an item from the timeline
  const handleSelectItem = useCallback(async (item: TimelineItem) => {
    // Navigate to the selected item
    if (item.type === 'note') {
      navigateTo({ type: 'note', id: item.id });
    } else if (item.type === 'conversation') {
      (window as { __chatClickAt?: { id: string; t: number } }).__chatClickAt = { id: item.id, t: performance.now() };
      console.debug('[perf] click conversation', item.id);
      navigateTo({ type: 'conversation', id: item.id });
      // Focus input after selection
      setTimeout(() => {
        chatInterfaceRef.current?.focusInput();
      }, 0);
    } else if (item.type === 'task') {
      navigateTo({ type: 'task', id: item.id });
    } else if (item.type === 'output') {
      setChipOutput(null);
      navigateTo({ type: 'output', id: item.id });
    }

    // Clear draft conversation when switching away from it
    setDraftConversation(null);

    if (item.type === 'conversation') {
      // Mark as read when user selects the conversation
      markAsRead(item.id);
    } else if (item.type === 'note') {
      // Load note content
      try {
        setNoteContent(await vaultService.readNote(item.id));
      } catch (error) {
        console.error('[App] Failed to load note:', error);
        setNoteContent(null);
      }
    }
    // For tasks, no additional loading needed - derived from tasks list
  }, [markAsRead, navigateTo]);

  // Handle deleting a note
  const handleDeleteNote = useCallback(async (filename: string) => {
    await vaultService.deleteNote(filename);
    // If this is the selected note, clear the selection
    if (selectedItem?.type === 'note' && selectedItem.id === filename) {
      setSelectedItem(null);
    }
    setNoteContent(null);
    // Reload notes list
    const loadedNotes = await vaultService.loadNotes();
    setNotes(loadedNotes);
  }, [selectedItem]);

  const loadVault = async (path: string) => {
    try {
      // Phase 2: in Tauri, the embedded server needs to know the vault
      // path before any /api/fs/* calls happen. setEmbeddedVaultPath spins
      // up (or rebinds) the axum listener and updates the API base URL.
      // No-op outside Tauri (standalone alloy-serve already knows its vault).
      if (isTauri()) {
        await setEmbeddedVaultPath(path);
      }

      vaultService.setVaultPath(path);
      skillRegistry.setVaultPath(path);
      // One request for everything below. Null when the vault needs setup or
      // the server is older; then each piece is read on its own.
      const startup = await vaultService.loadStartup();
      if (!startup) {
        // Ensure vault structure exists (creates missing dirs/skills)
        await vaultService.initializeVault(path);
      }
      const loadedConfig = startup ? startup.config : await vaultService.loadConfig();

      if (loadedConfig) {
        setConfig(loadedConfig);
        localStorage.setItem('vaultPath', path);

        // Render the last successful catalog immediately. The live refresh
        // below can take seconds on a cold server because it probes remote
        // endpoints and subscription CLIs; cache entries are isolated by vault
        // and filtered to providers that still exist in this config.
        const configuredProviderIds = new Set(loadedConfig.providers?.map(provider => provider.id) ?? []);
        const cachedModels = loadCachedModelCatalog(path).filter(model => {
          const providerId = model.provider ?? model.key.split('/')[0];
          return configuredProviderIds.has(providerId);
        });
        setAvailableModels(cachedModels);

        // Pull the live model list from the embedded alloy-server. This is
        // the only source of truth for available models in the all-server
        // architecture; the SPA no longer bundles per-provider lists.
        //
        // Deliberately NOT awaited: discovery spawns CLI subprocesses and
        // probes remote endpoints, so it can take seconds (much longer when a
        // configured endpoint is unreachable and has to hit its connect
        // timeout). Awaiting it here used to gate the entire first paint — on a
        // real vault that was ~6.6s of the ~7.0s startup, with all vault I/O
        // finishing in the remaining ~0.3s. The picker fills in when discovery
        // lands; until then the config-declared model is used.
        // Which providers are local comes from config, so it's known even
        // when a local model's host can't be reached for discovery.
        void fetchProviderLocalities()
          .then(setProviderLocalities)
          .catch(e => console.warn('[App] /api/providers fetch failed (non-fatal):', e));

        void fetchAvailableModelList()
          .then(loadedModels => {
            if (loadedModels.length > 0) saveCachedModelCatalog(path, loadedModels);
            setAvailableModels(current => {
              if (loadedModels.length === 0 && current.length > 0) {
                console.warn('[App] initial /api/models returned an empty catalog; keeping the cached models');
                return current;
              }
              return modelListsMatch(current, loadedModels) ? current : loadedModels;
            });

            // Warn loudly when defaultModel can't be honored. Without this the
            // SPA silently substitutes availableModels[0] in `getDefaultChoice`.
            if (
              loadedConfig.defaultModel &&
              loadedModels.length > 0 &&
              !loadedModels.some(m => m.key === loadedConfig.defaultModel)
            ) {
              showToast(
                `defaultModel "${loadedConfig.defaultModel}" isn't available — edit config.yaml or pick another model.`,
                'error',
              );
            }
          })
          .catch(e => console.warn('[App] /api/models fetch failed (non-fatal):', e));

        // Load all vault data in parallel
        const [loadedConversations, loadedTasks, loadedNotes, , loadedMemory] = startup
          ? await Promise.all([
            startup.conversations,
            startup.tasks,
            startup.notes,
            skillRegistry.loadSkillFiles(startup.skills.files),
            startup.memory,
          ])
          : await Promise.all([
            // Metadata-only summaries (one batched header read); message bodies are
            // loaded lazily when a conversation is opened.
            vaultService.loadConversationSummaries(),
            vaultService.loadTasks(),
            vaultService.loadNotes(),
            refreshSkills().catch(error => console.warn('[App] skill load failed (non-fatal):', error)),
            vaultService.loadMemory(),
          ]);

        setConversations(loadedConversations);
        setTasks(loadedTasks);
        setNotes(loadedNotes);
        if (startup) setSkillNotes(startup.skills.notes);
        setMemory(loadedMemory);

        // Empty conversations do not have vault files yet. If iOS terminated
        // the web content process in the background, selectionStorage restores
        // the selected id but React state cannot restore the draft object. Do
        // that before first paint so the mobile composer has somewhere to send.
        const restoredSelection = selectedItemRef.current;
        if (
          restoredSelection?.type === 'conversation'
          && !loadedConversations.some(conversation => conversation.id === restoredSelection.id)
        ) {
          const choice = chooseDefaultChoice(loadedConfig, cachedModels);
          if (choice) {
            const now = new Date().toISOString();
            setDraftConversation(previous => previous?.id === restoredSelection.id ? previous : {
              id: restoredSelection.id,
              created: now,
              updated: now,
              ...choice,
              messages: [],
            });
          }
        }

        // Reconnect to any in-flight streaming sessions.
        reconnectToActiveSessions({
          startStreaming,
          updateStreamingContent,
          setStreamingThinkingState,
          updateStreamingThinking,
          finishStreamingThinking,
          completeStreaming,
          stopStreaming,
        }).catch(e => console.error('Failed to reconnect to active streams:', e));
      } else if (localStorage.getItem('vaultPath') === path) {
        throw new Error('config.yaml is missing from your saved vault. Restore the file and retry.');
      }
    } catch (error) {
      console.error('Error loading vault:', error);
      if (isBackendUnreachable(error)) {
        setInitError({
          title: 'Backend unreachable',
          detail:
            'Could not reach the Alloy backend. If this is a dev session, make sure `tauri dev` is running; ' +
            'if you opened the app from another device via Tailscale, the desktop needs "Share on Network" enabled.',
        });
      } else {
        // Keep the saved vault path. This used to erase it, so a transient
        // failure (folder not mounted yet after a restart, permissions, an
        // unparseable config) permanently forgot the vault and dropped the user
        // on the setup screen with no explanation. Show the real reason instead
        // and let them retry — the path is still valid, the read just failed.
        // Neutral title: this catches more than vault problems (a busy share
        // port, for one), and leading with "couldn't open your vault" sent us
        // chasing the wrong cause once already. Let the underlying message —
        // which is written to be actionable — speak first.
        setInitError({
          title: "Alloy couldn't start",
          detail:
            `${error instanceof Error ? error.message : String(error)}\n\n` +
            `Vault: ${path}\n` +
            'It is still saved, so nothing is lost. If it lives in a synced folder it may not be ' +
            'ready yet after a restart — retry in a moment.',
        });
      }
    } finally {
      setIsLoading(false);
    }
  };

  // Set the ref so handleConfigChanged can call loadVault
  loadVaultRef.current = loadVault;

  const handleVaultSelected = async (path: string, provider: ProviderType, credential: string) => {
    // Write a v2 config with the chosen provider under `providers:`.
    const lines: string[] = ['version: 2'];
    if (provider === 'mlx') {
      const endpoint = credential.trim().replace(/\/+$/, '');
      const baseUrl = endpoint.endsWith('/v1') ? endpoint : `${endpoint}/v1`;
      lines.push(
        'defaultModel: ""', // oMLX models are discovered from the endpoint
        '',
        'providers:',
        '  - id: mlx',
        '    kind: openai_compatible',
        `    baseUrl: ${JSON.stringify(baseUrl)}`,
        '    local: true',
      );
    } else {
      // OpenRouter is the cloud gateway for all hosted models (Claude, GPT, Gemini, …).
      lines.push(
        'defaultModel: openrouter/anthropic/claude-sonnet-4.5',
        '',
        'providers:',
        '  - id: openrouter',
        '    kind: openai_compatible',
        '    baseUrl: https://openrouter.ai/api/v1',
        `    apiKey: ${JSON.stringify(credential.trim())}`,
      );
    }
    lines.push('', '# API keys for skills', '# serperApiKey: ...', '');

    vaultService.setVaultPath(path);
    await vaultService.createConfig(lines.join('\n'));
    await loadVault(path);
  };

  // Helper to get the default model and effort for new conversations. Only
  // returns a key that actually exists in availableModels, so the picker always shows a
  // selected model rather than falling back to "Select Model".
  // Whether the vault declares any model provider. Deliberately derived from
  // config.yaml rather than from the live catalog: discovery is asynchronous
  // and can transiently fail or return nothing (unreachable endpoints, a CLI
  // that failed to spawn), and using the catalog here made a momentary blip
  // replace the whole chat UI with "No Provider Configured".
  const hasProvider = (config?.providers?.length ?? 0) > 0 || availableModels.length > 0;

  const getDefaultChoice = () => chooseDefaultChoice(config, availableModels);

  /** Opens a new draft conversation; false is for drafts nobody asked for. */
  const startDraftConversation = (focusComposer: boolean) => {
    const choice = getDefaultChoice();
    if (!choice) {
      showToast('No provider configured. Please add a provider in Settings.', 'error');
      return;
    }

    const now = new Date();
    const date = now.toISOString().split('T')[0];
    const time = now.toTimeString().slice(0, 5).replace(':', '');
    const hash = Math.random().toString(16).slice(2, 6);

    const newConversation: Conversation = {
      id: `${date}-${time}-${hash}`,
      created: now.toISOString(),
      updated: now.toISOString(),
      ...choice,
      messages: [],
    };
    // Store as draft until first message is sent
    setDraftConversation(newConversation);
    setNoteContent(null);
    navigateTo({ type: 'conversation', id: newConversation.id });
    // Asked for: focus the composer even from the search box. A draft the app
    // opens by itself leaves focus to ChatInterface, which won't take it from
    // a field being typed in.
    if (!focusComposer) return;
    setTimeout(() => {
      chatInterfaceRef.current?.focusInput();
    }, 0);
  };
  const handleNewConversation = () => startDraftConversation(true);

  // Keyboard shortcuts (Cmd+N, Cmd+,, Cmd+F, Escape)
  useKeyboardShortcuts({
    showSettings, showFind, selectedItem,
    onNewConversation: handleNewConversation,
    setShowSettings, setShowFind,
    setSelectedItem, setNoteContent,
    sidebarRef, findRef,
  });

  // Keep the main pane useful without a separate landing mode: desktop starts a
  // transient draft when nothing is selected; mobile does so on entering chat.
  useEffect(() => {
    if ((!isMobile || mobileView === 'conversation') && !selectedItem && config && availableModels.length > 0) {
      startDraftConversation(false);
    }
  }, [isMobile, mobileView, selectedItem, config, availableModels.length]);

  // A file chip opens its thread's output, on that file, in the main view;
  // Back returns to the thread.
  const handleOpenFile = useCallback((path: string) => {
    const folder = outputFolderOf(path);
    setDraftConversation(null);
    setNoteContent(null);
    setChipOutput(folder);
    navigateTo({ type: 'output', id: folder, file: path === folder ? undefined : path });
    if (isMobile) setMobileView('conversation');
  }, [navigateTo, isMobile]);
  const selectedOutput = useMemo(() => {
    if (selectedItem?.type !== 'output') return null;
    const thread = threadFor(selectedItem.id.split('/').pop() || '', conversations);
    return { ...selectedItem, title: thread?.title, threadId: thread?.id };
  }, [selectedItem, conversations]);
  // Another of its files: the same place, so Back still leads out of it.
  const handleSelectOutputFile = useCallback((file: string) => {
    if (selectedItem?.type === 'output') setSelectedItem({ ...selectedItem, file });
  }, [selectedItem, setSelectedItem]);

  const handleSelectNote = async (filename: string) => {
    if (!vaultService.getVaultPath()) return;
    // Don't navigate to the same note we're already viewing
    if (selectedItem?.type === 'note' && selectedItem.id === filename) {
      return;
    }

    try {
      const content = await vaultService.readNote(filename);
      if (content === null) {
        const displayName = filename.replace(/\.md$/, '');
        showToast(`Note "${displayName}" doesn't exist`, 'warning');
        return;
      }
      // Clear draft conversation and select note
      setDraftConversation(null);
      navigateTo({ type: 'note', id: filename });
      setNoteContent(content);
    } catch (error) {
      console.error('[App] Failed to load note:', error);
      showToast(`Failed to load note`, 'error');
    }
  };

  const persistModelPreferences = useCallback(async (
    current: ModelPreferences,
    next: ModelPreferences,
  ) => {
    if (current === next) return;
    const apply = (preferences: ModelPreferences) => {
      setConfig(previous => previous ? { ...previous, ...preferences } : previous);
    };
    try {
      const vaultPathForSave = vaultService.getVaultPath();
      if (vaultPathForSave) markSelfWrite(`${vaultPathForSave}/config.yaml`);
      await persistModelPreferencesOptimistically(
        current,
        next,
        apply,
        preferences => vaultService.updateModelPreferences(preferences),
      );
    } catch (error) {
      console.error('Failed to persist model preferences:', error);
      showToast('Could not save model preferences. The previous settings were restored.', 'error');
    }
  }, [markSelfWrite, showToast]);

  const handleToggleFavorite = useCallback(async (modelKey: string) => {
    const current: ModelPreferences = {
      defaultModel: config?.defaultModel ?? '',
      defaultEffort: config?.defaultEffort,
      favoriteModels: config?.favoriteModels ?? [],
    };
    await persistModelPreferences(current, toggleFavoritePreference(current, modelKey));
  }, [config?.defaultModel, config?.defaultEffort, config?.favoriteModels, persistModelPreferences]);

  const handleSetDefaultModel = useCallback(async (modelKey: string, effort?: string) => {
    const current: ModelPreferences = {
      defaultModel: config?.defaultModel ?? '',
      defaultEffort: config?.defaultEffort,
      favoriteModels: config?.favoriteModels ?? [],
    };
    await persistModelPreferences(current, setDefaultPreference(current, modelKey, effort));
  }, [config?.defaultModel, config?.defaultEffort, config?.favoriteModels, persistModelPreferences]);

  /// Applies a model switch, having already decided any disclosure is intended.
  const applyModelChange = (modelKey: string) => {
    if (!currentConversation) return;

    const modelChanged = modelKey !== currentConversation.model;

    if (modelChanged) {
      const logMessage: Message = {
        role: 'log',
        timestamp: new Date().toISOString(),
        content: `Switched to ${modelKey}`,
      };
      // The effort carries over when the new model has it; else its default.
      const chosen = currentConversation.effort
        ?? resolveModelChoice(currentConversation.model, availableModels).effort;
      const effort = effortAfterSwitch(chosen, availableModels.find(m => m.key === modelKey));
      const updatedConversation: Conversation = withEffort({
        ...currentConversation,
        model: modelKey,
        messages: [...currentConversation.messages, logMessage],
      }, effort);
      // Update draft or conversation in list
      setDraftConversation(prev => prev?.id === updatedConversation.id ? updatedConversation : prev);
      setConversations(prev => prev.map(c => c.id === updatedConversation.id ? updatedConversation : c));
    }
  };

  // Effort is the conversation's own setting; the next turn runs at it. The
  // model key comes too, as an older Antigravity key resolves to its family.
  const handleEffortChange = (effort: string | undefined, modelKey: string) => {
    if (!currentConversation) return;
    const updatedConversation = withEffort({ ...currentConversation, model: modelKey }, effort);
    setDraftConversation(prev => prev?.id === updatedConversation.id ? updatedConversation : prev);
    setConversations(prev => prev.map(c => c.id === updatedConversation.id ? updatedConversation : c));
  };

  const handleModelChange = (modelKey: string) => {
    if (!currentConversation) return;
    // The next turn replays this conversation's history to whichever model runs
    // it, so switching to a cloud model is itself the disclosure — ask first,
    // while declining is still possible.
    const reason = modelSwitchDisclosure(currentConversation, modelKey, availableModels);
    if (reason) {
      setPendingModelSwitch({ model: modelKey, reason });
      return;
    }
    applyModelChange(modelKey);
  };

  // handleSendMessage wrapper: ChatInterface calls with (content, attachments, onChunk, signal)
  // but useSendMessage needs currentConversation as first arg
  const handleSendMessageForChat = useCallback(async (content: string, attachments: Attachment[], onChunk?: (text: string) => void, signal?: AbortSignal): Promise<void> => {
    if (!currentConversation) return;
    await handleSendMessage(currentConversation, content, attachments, onChunk, signal);
  }, [currentConversation, handleSendMessage]);

  const handleSelectConversation = async (id: string, _addToHistory = true, messageId?: string) => {
    // Store messageId for scrolling after conversation loads
    setPendingScrollToMessageId(messageId || null);

    // Don't navigate to the same conversation we're already viewing
    if (currentConversation?.id === id && !selectedNote) {
      return;
    }

    // Mark as read when user selects the conversation
    markAsRead(id);

    // Clear other selections
    setNoteContent(null);
    setDraftConversation(null);
    navigateTo({ type: 'conversation', id });

    // Focus input after selection
    setTimeout(() => {
      chatInterfaceRef.current?.focusInput();
    }, 0);
  };

  const handleRenameConversation = async (oldId: string, newTitle: string) => {
    try {
      // Find the old file path and mark it for self-write
      const vaultPathForRename = vaultService.getVaultPath();
      if (vaultPathForRename) {
        const oldFilePath = await vaultService.getConversationFilePath(oldId);
        if (oldFilePath) {
          markSelfWrite(oldFilePath);
        }
        // Mark the new file path that will be created
        const newFilename = vaultService.generateFilename(oldId, newTitle);
        const newFilePath = `${vaultPathForRename}/conversations/${newFilename}`;
        markSelfWrite(newFilePath);
      }
      const updatedConversation = await vaultService.renameConversation(oldId, newTitle);
      if (updatedConversation) {
        setConversations((prev) =>
          prev.map((c) => (c.id === oldId ? updatedConversation : c))
        );
        // Also update draft if it's the renamed conversation
        setDraftConversation(prev => prev?.id === oldId ? updatedConversation : prev);
      }
    } catch (error) {
      console.error('Error renaming conversation:', error);
      showToast('Failed to rename conversation. Please try again.', 'error');
    }
  };

  const handleDeleteConversation = async (id: string) => {
    try {
      // Stop streaming if this conversation is streaming
      stopStreaming(id);

      // Mark as self-write to avoid watcher triggering on our own delete
      const vaultPathForDelete = vaultService.getVaultPath();
      if (vaultPathForDelete) {
        const filePath = await vaultService.getConversationFilePath(id);
        if (filePath) {
          markSelfWrite(filePath);
        }
      }
      const deleted = await vaultService.deleteConversation(id);
      if (deleted) {
        setConversations((prev) => prev.filter((c) => c.id !== id));
        setDraftConversation(prev => prev?.id === id ? null : prev);

        if (selectedItem?.type === 'conversation' && selectedItem.id === id) {
          setSelectedItem(null);
        }
      }
    } catch (error) {
      console.error('Error deleting conversation:', error);
      showToast('Failed to delete conversation. Please try again.', 'error');
    }
  };


  if (isLoading) {
    return <div className="loading">Loading...</div>;
  }

  if (initError) {
    return (
      <div className="loading" style={{ flexDirection: 'column', gap: 'var(--space-4)', padding: 'var(--space-8)', textAlign: 'center' }}>
        <div style={{ fontWeight: 600 }}>{initError.title}</div>
        <div style={{ maxWidth: 480, opacity: 0.85, whiteSpace: 'pre-wrap' }}>{initError.detail}</div>
        <Button variant="secondary" onPress={() => window.location.reload()}>Retry</Button>
      </div>
    );
  }

  if (!config) {
    return (
      <>
        <VaultSetup
          onVaultSelected={handleVaultSelected}
          onExistingVault={loadVault}
          onError={(msg) => showToast(msg, 'error')}
        />
        <ToastContainer messages={toasts} onDismiss={dismissToast} />
      </>
    );
  }

  // Handle deleting a task
  const handleDeleteTask = async (taskId: string) => {
    try {
      const vaultPathForDelete = vaultService.getVaultPath();
      if (vaultPathForDelete) {
        const filePath = await vaultService.getTaskFilePath(taskId);
        if (filePath) markSelfWrite(filePath);
      }
      await vaultService.deleteTask(taskId);
      setTasks(prev => prev.filter(t => t.id !== taskId));
    } catch (error) {
      console.error('Error deleting task:', error);
    }
  };

  // Handle "Ask about this" from task detail view - creates a spinoff conversation
  const handleAskAboutTask = async (task: ScheduledTask) => {
    // Get the latest triggered response (most recent assistant message)
    const latestResponse = task.messages
      ?.filter(m => m.role === 'assistant')
      .pop();

    if (!latestResponse) {
      console.warn('No response to ask about');
      return;
    }

    // Create a new conversation with the task response as context
    // Use standard ID format (YYYY-MM-DD-HHMM-hash) to match vault watcher expectations
    const now = new Date();
    const date = now.toISOString().split('T')[0];
    const time = now.toTimeString().slice(0, 5).replace(':', '');
    const hash = Math.random().toString(16).slice(2, 6);
    const newId = `${date}-${time}-${hash}`;
    const nowISO = now.toISOString();
    const choice = getDefaultChoice() ?? { model: task.model, effort: task.effort };

    const newConversation: Conversation = {
      id: newId,
      created: nowISO,
      updated: nowISO,
      ...choice,
      title: `Re: ${task.title || 'Task'}`,
      messages: [
        {
          role: 'user',
          content: `Context from scheduled task "${task.title}":\n\n${latestResponse.content}`,
          timestamp: nowISO,
        },
      ],
    };

    // Mark self-write to prevent vault watcher from creating a duplicate
    const vaultPathForSave = vaultService.getVaultPath();
    if (vaultPathForSave) {
      const filename = vaultService.generateFilename(newConversation.id, newConversation.title);
      markSelfWrite(`${vaultPathForSave}/conversations/${filename}`);
    }

    // Save the new conversation
    await vaultService.saveConversation(newConversation);

    // Update state
    setConversations(prev => [newConversation, ...prev]);
    setDraftConversation(null);
    navigateTo({ type: 'conversation', id: newConversation.id });
  };

  const headerActions = {
    newConversation: () => {
      handleNewConversation();
      if (isMobile) setMobileView('conversation');
    },
    openSettings: () => setShowSettings(true),
  };

  return (
    <TaskProvider tasks={tasks}>
      <ProviderLocalityContext.Provider value={providerLocalities}>
      <HeaderActionsProvider value={headerActions}>
        <UpdateChecker />
        {pendingModelSwitch && (
          <AlloyDialog
            isOpen
            onOpenChange={(open) => { if (!open) setPendingModelSwitch(null); }}
            size="compact"
            title="Send to the cloud?"
          >
            {() => (
              <div className="disclosure-dialog">
                <p className="disclosure-lede">
                  {pendingModelSwitch.reason === 'private-material'
                    ? 'This conversation includes notes only local models can read.'
                    : pendingModelSwitch.reason === 'unknown-origin'
                      ? 'This conversation’s model isn’t reachable, so it may have been running locally.'
                      : 'Nothing in this conversation has left your machine yet.'}
                </p>
                <p className="disclosure-detail">
                  Continuing sends every message so far to{' '}
                  <strong>
                    {/* Drop the "(subscription)" qualifier: it speaks to billing,
                        and the only question here is who receives the text. */}
                    {providerLabel(undefined, pendingModelSwitch.model).replace(/\s*\(subscription\)$/, '')}
                  </strong>.
                </p>
                <div className="disclosure-actions">
                  <Button variant="secondary" onPress={() => setPendingModelSwitch(null)}>
                    Cancel
                  </Button>
                  <Button
                    variant="danger"
                    onPress={() => {
                      const target = pendingModelSwitch.model;
                      setPendingModelSwitch(null);
                      applyModelChange(target);
                    }}
                  >
                    Send anyway
                  </Button>
                </div>
              </div>
            )}
          </AlloyDialog>
        )}
        {memory && (
          <MemoryWarning
            sizeBytes={memory.sizeBytes}
            onEdit={() => handleSelectNote('memory.md')}
          />
        )}
        <FileOpenerContext.Provider value={handleOpenFile}>
        <div className="app">
        {isMobile ? (
          // Mobile layout - show one view at a time. The list stays mounted,
          // only hidden, so Back finds it where it was: scrolled, searched,
          // its long-list row heights still measured.
          <>
            <Sidebar
              ref={sidebarRef}
              fullScreen
              hidden={mobileView !== 'list'}
              onMobileBack={() => setMobileView('conversation')}
              timelineItems={timelineItems}
              activeFilter={timelineFilter}
              onFilterChange={setTimelineFilter}
              selectedItemId={selectedItemId}
              onSelectItem={async (item) => {
                await handleSelectItem(item);
                setMobileView('conversation');
              }}
              streamingConversationIds={getStreamingConversationIds()}
              unreadConversationIds={getUnreadConversationIds()}
              availableModels={availableModels}
              externalEditor={externalEditor}
              onRenameConversation={handleRenameConversation}
              onDeleteConversation={handleDeleteConversation}
              onDeleteTask={handleDeleteTask}
              onDeleteNote={handleDeleteNote}
            />
          {mobileView === 'conversation' && (
          <div className="main-panel" ref={mainPanelRef}>
            {showFind && (
              <FindInConversation
                ref={findRef}
                containerRef={mainPanelRef}
                onClose={() => setShowFind(false)}
              />
            )}
            {selectedItem?.type === 'task' && selectedTask ? (
              // Mobile: viewing a task
              <React.Suspense fallback={<div className="loading">Loading task…</div>}>
                <TaskDetailView
                  onOpenSettings={() => setShowSettings(true)}
                  key={selectedTask.id}
                  task={selectedTask}
                  availableModels={availableModels}
                  favoriteModels={config?.favoriteModels}
                  onToggleFavorite={handleToggleFavorite}
                  onSetDefault={handleSetDefaultModel}
                  defaultModel={config?.defaultModel}
                  defaultEffort={config?.defaultEffort}
                  onBack={() => setMobileView('list')}
                  canGoBack={true}
                  onRunComplete={async () => {
                    const refreshed = await vaultService.loadTask(selectedTask.id);
                    if (refreshed) {
                      setTasks(prev => prev.map(t => t.id === refreshed.id ? refreshed : t));
                    }
                  }}
                  onAskAbout={handleAskAboutTask}
                  onTaskUpdated={(updated) => {
                    setTasks(prev => prev.map(t => t.id === updated.id ? updated : t));
                  }}
                />
              </React.Suspense>
            ) : selectedOutput ? (
              <OutputView
                key={selectedOutput.id}
                folder={selectedOutput.id}
                file={selectedOutput.file}
                title={selectedOutput.title}
                threadId={selectedOutput.threadId}
                onSelectFile={handleSelectOutputFile}
                onOpenThread={id => handleSelectConversation(id)}
                onBack={chipOutput === selectedOutput.id && canGoBack ? goBack : () => setMobileView('list')}
                canGoBack={true}
              />
            ) : selectedItem?.type === 'note' ? (
              // Mobile: viewing a note
              selectedNote ? (
                <NoteViewer
                  key={selectedNote.filename}
                  content={selectedNote.content}
                  filename={selectedNote.filename}
                  onNavigateToNote={handleSelectNote}
                  onNavigateToConversation={(conversationId, messageId) => handleSelectConversation(conversationId, true, messageId)}
                  onSaveNote={handleSaveNoteEdit}
                  availableModels={availableModels}
                  favoriteModels={config?.favoriteModels}
                  onToggleFavorite={handleToggleFavorite}
                  onSetDefault={handleSetDefaultModel}
                  defaultModel={config?.defaultModel}
                  conversations={conversations}
                  onBack={() => setMobileView('list')}
                  canGoBack={true}
                />
              ) : (
                // Loading state while note content loads
                <div style={{ display: 'flex', flex: 1, alignItems: 'center', justifyContent: 'center' }}>
                  <span>Loading...</span>
                </div>
              )
            ) : (
              // Mobile: conversation view
              <ChatInterface
                ref={chatInterfaceRef}
                conversation={currentConversation}
                onSendMessage={handleSendMessageForChat}
                parentTitle={parentTitle}
                onSaveAttachment={handleSaveAttachment}
                loadImageAsBase64={handleLoadImageAsBase64}
                hasProvider={hasProvider}
                onModelChange={handleModelChange}
                onEffortChange={handleEffortChange}
                availableModels={availableModels}
                favoriteModels={config?.favoriteModels}
                onToggleFavorite={handleToggleFavorite}
                onSetDefault={handleSetDefaultModel}
                defaultModel={config?.defaultModel}
                defaultEffort={config?.defaultEffort}
                sonioxApiKey={config?.sonioxApiKey}
                compaction={config?.compaction}
                onNavigateToNote={handleSelectNote}
                onNavigateToConversation={(conversationId, messageId) => handleSelectConversation(conversationId, true, messageId)}
                scrollToMessageId={pendingScrollToMessageId}
                onScrollComplete={() => setPendingScrollToMessageId(null)}
                onMobileBack={() => setMobileView('list')}
              />
            )}
          </div>
          )}
          </>
        ) : (
          // Desktop layout - sidebar + main panel
          <>
            <Sidebar
              ref={sidebarRef}
              timelineItems={timelineItems}
              activeFilter={timelineFilter}
              onFilterChange={setTimelineFilter}
              selectedItemId={selectedItemId}
              onSelectItem={handleSelectItem}
              streamingConversationIds={getStreamingConversationIds()}
              unreadConversationIds={getUnreadConversationIds()}
              availableModels={availableModels}
              externalEditor={externalEditor}
              onRenameConversation={handleRenameConversation}
              onDeleteConversation={handleDeleteConversation}
              onDeleteTask={handleDeleteTask}
              onDeleteNote={handleDeleteNote}
            />
      <div className="main-panel" ref={mainPanelRef}>
        {showFind && (
          <FindInConversation
            ref={findRef}
            containerRef={mainPanelRef}
            onClose={() => setShowFind(false)}
          />
        )}
        {selectedTask ? (
          <React.Suspense fallback={<div className="loading">Loading task…</div>}>
            <TaskDetailView
              onOpenSettings={() => setShowSettings(true)}
              key={selectedTask.id}
              task={selectedTask}
              availableModels={availableModels}
              favoriteModels={config?.favoriteModels}
              onToggleFavorite={handleToggleFavorite}
              onSetDefault={handleSetDefaultModel}
              defaultModel={config?.defaultModel}
              defaultEffort={config?.defaultEffort}
              onBack={goBack}
              canGoBack={canGoBack}
              onRunComplete={async () => {
                const refreshed = await vaultService.loadTask(selectedTask.id);
                if (refreshed) {
                  setTasks(prev => prev.map(t => t.id === refreshed.id ? refreshed : t));
                }
              }}
              onAskAbout={handleAskAboutTask}
              onTaskUpdated={(updated) => {
                setTasks(prev => prev.map(t => t.id === updated.id ? updated : t));
              }}
            />
          </React.Suspense>
        ) : selectedOutput ? (
          <OutputView
            key={selectedOutput.id}
            folder={selectedOutput.id}
            file={selectedOutput.file}
            title={selectedOutput.title}
            threadId={selectedOutput.threadId}
            onSelectFile={handleSelectOutputFile}
            onOpenThread={id => handleSelectConversation(id)}
            onBack={goBack}
            canGoBack={canGoBack}
          />
        ) : selectedNote ? (
          <NoteViewer
            key={selectedNote.filename}
            content={selectedNote.content}
            filename={selectedNote.filename}
            onNavigateToNote={handleSelectNote}
            onNavigateToConversation={(conversationId, messageId) => handleSelectConversation(conversationId, true, messageId)}
            onSaveNote={handleSaveNoteEdit}
            availableModels={availableModels}
            favoriteModels={config?.favoriteModels}
            onToggleFavorite={handleToggleFavorite}
            onSetDefault={handleSetDefaultModel}
            defaultModel={config?.defaultModel}
            conversations={conversations}
            onBack={goBack}
            canGoBack={canGoBack}
          />
        ) : (
          <ChatInterface
            ref={chatInterfaceRef}
            conversation={currentConversation}
            onSendMessage={handleSendMessageForChat}
            parentTitle={parentTitle}
            onSaveAttachment={handleSaveAttachment}
            loadImageAsBase64={handleLoadImageAsBase64}
            hasProvider={hasProvider}
            onModelChange={handleModelChange}
            onEffortChange={handleEffortChange}
            availableModels={availableModels}
            favoriteModels={config?.favoriteModels}
            onToggleFavorite={handleToggleFavorite}
            onSetDefault={handleSetDefaultModel}
            defaultModel={config?.defaultModel}
            defaultEffort={config?.defaultEffort}
            sonioxApiKey={config?.sonioxApiKey}
            compaction={config?.compaction}
            onNavigateToNote={handleSelectNote}
            onNavigateToConversation={(conversationId, messageId) => handleSelectConversation(conversationId, true, messageId)}
            scrollToMessageId={pendingScrollToMessageId}
            onScrollComplete={() => setPendingScrollToMessageId(null)}
            onBack={goBack}
            canGoBack={canGoBack}
          />
        )}
      </div>
          </>
        )}
      {showSettings && (
        <Settings
          onClose={() => setShowSettings(false)}
          vaultPath={vaultPath}
          externalEditor={externalEditor}
          onExternalEditorChange={handleSetExternalEditor}
        />
      )}
      <ToastContainer messages={toasts} onDismiss={dismissToast} />
      <DebugOverlay />
      </div>
      </FileOpenerContext.Provider>
      </HeaderActionsProvider>
      </ProviderLocalityContext.Provider>
    </TaskProvider>
  );
}

function App() {
  return (
    <ErrorBoundary>
      <StreamingProvider>
        <MessageQueueProvider>
          <ContextMenuProvider>
            <AppContent />
            <ContextMenu />
          </ContextMenuProvider>
        </MessageQueueProvider>
      </StreamingProvider>
    </ErrorBoundary>
  );
}

export default App;
