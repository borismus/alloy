import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { TaskProvider } from '../contexts/TaskContext';
import type { ScheduledTask, TimelineFilter, TimelineItem } from '../types';
import { Sidebar } from './Sidebar';
import { HeaderActionsProvider } from '../contexts/HeaderActionsContext';
import { resetComposerDraftsForTest, setComposerDraft } from '../services/composerDrafts';
import { searchVault } from '../services/vaultSearch';
import { vaultService } from '../services/vault';

// Server-side body search; tests opt in to hits, everything else sees none.
vi.mock('../services/vaultSearch', () => ({ searchVault: vi.fn(async () => []) }));

const ITEM: TimelineItem = {
  type: 'conversation',
  id: 'conversation-1',
  title: 'A searchable conversation',
  lastUpdated: new Date('2024-01-10T12:00:00Z').getTime(),
  conversation: {
    id: 'conversation-1',
    created: '2024-01-10T12:00:00Z',
    updated: '2024-01-10T12:00:00Z',
    model: 'openrouter/test-model',
    title: 'A searchable conversation',
    messages: [],
  },
};

function renderSidebar(overrides: {
  onNewConversation?: () => void;
  onSelectItem?: (item: TimelineItem) => void;
  activeFilter?: TimelineFilter;
  fullScreen?: boolean;
  timelineItems?: TimelineItem[];
  tasks?: ScheduledTask[];
  streamingConversationIds?: string[];
  unreadConversationIds?: string[];
} = {}) {
  return render(
    <TaskProvider tasks={overrides.tasks ?? []}>
      <HeaderActionsProvider value={{ newConversation: overrides.onNewConversation ?? vi.fn(), openSettings: vi.fn() }}>
      <Sidebar
        timelineItems={overrides.timelineItems ?? [ITEM]}
        activeFilter={overrides.activeFilter ?? 'all'}
        onFilterChange={vi.fn()}
        selectedItemId={null}
        onSelectItem={overrides.onSelectItem ?? vi.fn()}
        streamingConversationIds={overrides.streamingConversationIds ?? []}
        unreadConversationIds={overrides.unreadConversationIds ?? []}
        availableModels={[]}
        onRenameConversation={vi.fn()}
        onDeleteConversation={vi.fn()}
        onDeleteTask={vi.fn()}
        onDeleteNote={vi.fn()}
        externalEditor="system"
        fullScreen={overrides.fullScreen}
        onMobileBack={overrides.fullScreen ? vi.fn() : undefined}
      />
      </HeaderActionsProvider>
    </TaskProvider>,
  );
}

beforeEach(() => {
  vi.useFakeTimers();
  window.matchMedia = vi.fn().mockReturnValue({
    matches: false,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  });
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it('does not rerender timeline rows for each search-field keystroke', () => {
  const formatDate = vi
    .spyOn(Date.prototype, 'toLocaleDateString')
    .mockReturnValue('Jan 10');

  renderSidebar();

  expect(formatDate).toHaveBeenCalled();
  formatDate.mockClear();

  fireEvent.change(screen.getByPlaceholderText('Search...'), {
    target: { value: 'a' },
  });

  // The controlled input updates immediately, but its live value is isolated
  // from the expensive timeline until the existing debounce expires.
  expect((screen.getByPlaceholderText('Search...') as HTMLInputElement).value).toBe('a');
  expect(formatDate).not.toHaveBeenCalled();

  act(() => vi.advanceTimersByTime(200));
  expect(formatDate).toHaveBeenCalled();
});

it('shows a persistent red state when the latest task run failed', () => {
  const failedTask: ScheduledTask = {
    id: 'task-failed',
    created: '2026-08-01T08:00:00Z',
    updated: '2026-08-02T08:00:00Z',
    title: 'Morning report',
    model: 'mlx-local/Qwen',
    enabled: true,
    prompt: 'Prepare report',
    schedule: { cron: '0 8 * * *', timezone: 'UTC' },
    history: [{
      timestamp: '2026-08-02T08:00:00Z',
      result: 'error',
      reasoning: '',
      error: 'Model host is offline',
    }],
    messages: [],
  };
  const failedItem: TimelineItem = {
    type: 'task',
    id: failedTask.id,
    title: failedTask.title,
    lastUpdated: new Date(failedTask.updated).getTime(),
    task: failedTask,
  };

  renderSidebar({ timelineItems: [failedItem], tasks: [failedTask] });

  const indicator = screen.getByRole('img', { name: 'Latest task run failed' });
  expect(indicator.getAttribute('title')).toBe('Model host is offline');
  expect(indicator.closest('.timeline-item')?.classList.contains('task-failed')).toBe(true);
  expect(indicator.closest('.item-meta-start')).not.toBeNull();
});

it('shows a run in progress instead of the previous failure', () => {
  const heartbeatAt = new Date(Date.now() - 60 * 1000).toISOString();
  const runningTask: ScheduledTask = {
    id: 'task-running',
    created: '2026-08-01T08:00:00Z',
    updated: '2026-08-02T08:00:00Z',
    title: 'Morning report',
    model: 'mlx-local/Qwen',
    enabled: true,
    prompt: 'Prepare report',
    schedule: { cron: '0 8 * * *', timezone: 'UTC' },
    history: [{ timestamp: '2026-08-02T08:00:00Z', result: 'error', reasoning: '', error: 'Model host is offline' }],
    running: { host: 'smusmini', startedAt: heartbeatAt, heartbeatAt },
    messages: [],
  };
  const item: TimelineItem = {
    type: 'task',
    id: runningTask.id,
    title: runningTask.title,
    lastUpdated: new Date(runningTask.updated).getTime(),
    task: runningTask,
  };

  renderSidebar({ timelineItems: [item], tasks: [runningTask] });

  const indicator = screen.getByRole('img', { name: 'Task running' });
  expect(indicator.closest('.timeline-item')?.classList.contains('task-failed')).toBe(false);
  expect(screen.queryByRole('img', { name: 'Latest task run failed' })).toBeNull();
});

it('creates one conversation from the phone header plus button', () => {
  const onNewConversation = vi.fn();
  renderSidebar({ onNewConversation, fullScreen: true });

  fireEvent.click(screen.getByRole('button', { name: 'New conversation' }));

  expect(onNewConversation).toHaveBeenCalledTimes(1);
  expect(screen.queryByRole('menu')).toBeNull();
});

it('creates one conversation when the plus button is keyboard-activated', async () => {
  vi.useRealTimers();
  const onNewConversation = vi.fn();
  const user = userEvent.setup();
  renderSidebar({ onNewConversation, fullScreen: true });

  const newConversation = screen.getByRole('button', { name: 'New conversation' });
  newConversation.focus();
  await user.keyboard('{Enter}');

  expect(onNewConversation).toHaveBeenCalledTimes(1);
});

it('puts new conversation and settings in the phone list header, not the search row', () => {
  renderSidebar({ fullScreen: true });

  const header = screen.getByRole('heading', { name: 'Alloy' }).parentElement;
  const searchRow = screen.getByPlaceholderText('Search...').closest('.search-box');
  for (const name of ['New conversation', 'Open settings']) {
    const button = screen.getByRole('button', { name });
    expect(header?.contains(button)).toBe(true);
    expect(searchRow?.contains(button)).toBe(false);
  }
  expect(screen.queryByRole('button', { name: 'More creation options' })).toBeNull();
});

it('leaves the header actions to the item toolbar on desktop', () => {
  renderSidebar();
  expect(screen.queryByRole('button', { name: 'New conversation' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Open settings' })).toBeNull();
});

it('marks conversations that hold unsent composer text', () => {
  localStorage.clear();
  resetComposerDraftsForTest();
  renderSidebar();
  expect(screen.queryByRole('img', { name: 'Unsent draft' })).toBeNull();

  act(() => setComposerDraft(ITEM.id, 'not sent yet'));
  const marker = screen.getByRole('img', { name: 'Unsent draft' });
  expect(marker.closest('.item-meta-start')).not.toBeNull();
  expect(marker.closest('.item-title')).toBeNull();

  act(() => setComposerDraft(ITEM.id, ''));
  expect(screen.queryByRole('img', { name: 'Unsent draft' })).toBeNull();
});

it('shows one status dot at a time: streaming, then unread, then draft', () => {
  localStorage.clear();
  resetComposerDraftsForTest();
  act(() => setComposerDraft(ITEM.id, 'typed while it streams'));
  const dots = (container: HTMLElement) =>
    [...container.querySelectorAll('.item-meta-start > span:not(.item-date)')]
      .map((el) => el.className)
      .filter((c) => c.endsWith('-indicator'));

  const streaming = renderSidebar({ streamingConversationIds: [ITEM.id], unreadConversationIds: [ITEM.id] });
  expect(dots(streaming.container)).toEqual(['streaming-indicator']);
  streaming.unmount();

  const unread = renderSidebar({ unreadConversationIds: [ITEM.id] });
  expect(dots(unread.container)).toEqual(['unread-indicator']);
  unread.unmount();

  const read = renderSidebar();
  expect(dots(read.container)).toEqual(['draft-indicator']);
});

it('highlights the search term in result titles and snippets', async () => {
  vi.mocked(searchVault).mockResolvedValueOnce([
    { type: 'conversation', id: ITEM.id, title: ITEM.title, snippet: 'rode the Funicular up the hill' },
  ]);
  const item: TimelineItem = { ...ITEM, title: 'Funicular day trip' };
  renderSidebar({ timelineItems: [item] });
  const marks = () => Array.from(document.querySelectorAll('mark.search-match')).map(m => m.textContent);
  expect(marks()).toEqual([]);

  fireEvent.change(screen.getByPlaceholderText('Search...'), { target: { value: 'funicular' } });
  await act(async () => { vi.advanceTimersByTime(200); });
  await act(async () => { await Promise.resolve(); });

  // Original casing is kept; both the title and the server snippet are marked.
  expect(marks()).toEqual(['Funicular', 'Funicular']);
  expect(document.querySelector('.item-search-snippet')?.textContent).toBe('rode the Funicular up the hill');
});

it('keeps the type filter behind a toggle beside search', () => {
  renderSidebar();
  const toggle = screen.getByRole('button', { name: 'Filter by type' });
  expect(toggle.getAttribute('aria-expanded')).toBe('false');
  expect(screen.queryByRole('radio', { name: 'Notes' })).toBeNull();

  fireEvent.click(toggle);
  expect(toggle.getAttribute('aria-expanded')).toBe('true');
  expect(toggle.closest('.filter-toggle')?.classList.contains('open')).toBe(true);
  expect(screen.getByRole('radio', { name: 'Notes' })).toBeTruthy();

  fireEvent.click(toggle);
  expect(toggle.closest('.filter-toggle')?.classList.contains('open')).toBe(false);
  expect(screen.queryByRole('radio', { name: 'Notes' })).toBeNull();
});

it('marks the filter toggle while a filter other than All is applied', () => {
  renderSidebar({ activeFilter: 'notes' });
  const toggle = screen.getByRole('button', { name: 'Filter by type (filtered)' });
  expect(toggle.closest('.filter-toggle')?.classList.contains('active')).toBe(true);
});

it('restores the full timeline as soon as the search is cleared', async () => {
  const other: TimelineItem = { ...ITEM, id: 'conversation-2', title: 'Unrelated', conversation: { ...ITEM.conversation!, id: 'conversation-2', title: 'Unrelated' } };
  renderSidebar({ timelineItems: [ITEM, other] });

  fireEvent.change(screen.getByPlaceholderText('Search...'), { target: { value: 'searchable' } });
  await act(async () => { vi.advanceTimersByTime(200); });
  expect(screen.queryByText('Unrelated')).toBeNull();

  fireEvent.click(screen.getByRole('button', { name: 'Clear search' }));
  expect((screen.getByPlaceholderText('Search...') as HTMLInputElement).value).toBe('');
  expect(screen.getByText('Unrelated')).toBeTruthy();
});

it("opens a row's menu without selecting the row", async () => {
  vi.spyOn(vaultService, 'getConversationFilePath').mockResolvedValue(null);
  const onSelectItem = vi.fn();
  renderSidebar({ onSelectItem });

  fireEvent.click(screen.getByRole('button', { name: 'More actions' }));
  await act(async () => { await Promise.resolve(); });

  expect(vaultService.getConversationFilePath).toHaveBeenCalledWith(ITEM.id);
  expect(onSelectItem).not.toHaveBeenCalled();
});

it('shows a streaming reply on the date line, leaving the title its full width', () => {
  const { container } = renderSidebar({ streamingConversationIds: [ITEM.id] });

  const indicator = container.querySelector('.streaming-indicator');
  expect(indicator?.closest('.item-meta-start')).not.toBeNull();
  expect(indicator?.nextElementSibling?.classList.contains('item-date')).toBe(true);
  expect(container.querySelector('.item-preview .streaming-indicator')).toBeNull();
});

it('shows an unread reply on the date line too', () => {
  const { container } = renderSidebar({ unreadConversationIds: [ITEM.id] });

  const indicator = container.querySelector('.unread-indicator');
  expect(indicator?.closest('.item-meta-start')).not.toBeNull();
  expect(indicator?.nextElementSibling?.classList.contains('item-date')).toBe(true);
  expect(container.querySelector('.item-preview .unread-indicator')).toBeNull();
});

it('lists skills apart from notes under their own filter', () => {
  const note: TimelineItem = { type: 'note', id: 'Skills to learn.md', title: 'Skills to learn', lastUpdated: 2 };
  const skill: TimelineItem = { type: 'note', id: 'skills/flux-highlights/SKILL.md', title: 'flux-highlights', lastUpdated: 1 };
  const titles = () => screen.queryAllByText(/Skills to learn|flux-highlights/).map(el => el.textContent);

  const { unmount } = renderSidebar({ timelineItems: [ITEM, note, skill], activeFilter: 'skills' });
  expect(titles()).toEqual(['flux-highlights']);
  expect(screen.getByText('Skill')).toBeTruthy();
  unmount();

  renderSidebar({ timelineItems: [ITEM, note, skill], activeFilter: 'notes' });
  expect(titles()).toEqual(['Skills to learn']);
});

it('lists outputs under All, beside their threads, and alone under Outputs', () => {
  const output: TimelineItem = {
    type: 'output',
    id: 'outputs/2026-12-23-2151-901e-seattle-date-night-map',
    title: 'Seattle date night map',
    lastUpdated: 3,
    output: { folder: 'outputs/2026-12-23-2151-901e-seattle-date-night-map', files: ['app.js', 'index.html'], modified: 3 },
    threadId: '2026-12-23-2151-901e',
  };
  const onSelectItem = vi.fn();
  const { unmount } = renderSidebar({ timelineItems: [output, ITEM], onSelectItem });
  const row = document.querySelector(`[data-item-id="${output.id}"]`)!;
  expect(row.textContent).toContain('Output');
  // A page stands for its scripts and styles.
  expect(row.textContent).toContain('Web page');
  // Nothing to rename or delete there.
  expect(row.querySelector('.item-menu-btn')).toBeNull();
  fireEvent.click(row);
  expect(onSelectItem).toHaveBeenCalledWith(output);
  expect(screen.getByText('A searchable conversation')).toBeTruthy();
  unmount();

  renderSidebar({ timelineItems: [output, ITEM], activeFilter: 'outputs' });
  expect(screen.getByText('Seattle date night map')).toBeTruthy();
  expect(screen.queryByText('A searchable conversation')).toBeNull();
});

it('badges a VM thread, and only a VM thread, as VM', () => {
  const vmThread: TimelineItem = {
    ...ITEM,
    id: 'vm-thread',
    title: 'Tiny hi doggie web app',
    conversation: { ...ITEM.conversation!, id: 'vm-thread', model: 'claude-cli/opus', parentId: 'conversation-1', workspace: { agent: 'claude' } },
  };
  const thread: TimelineItem = {
    ...ITEM,
    id: 'thread',
    title: 'Plain thread',
    conversation: { ...ITEM.conversation!, id: 'thread', parentId: 'conversation-1' },
  };
  renderSidebar({ timelineItems: [vmThread, thread, ITEM] });

  const row = (id: string) => document.querySelector(`[data-item-id="${id}"]`)!;
  expect(row('vm-thread').textContent).toContain('VM');
  expect(row('thread').textContent).not.toContain('VM');
  expect(row('conversation-1').textContent).not.toContain('VM');
});

it('marks a VM thread whose last turn failed, and only while it stands failed', () => {
  const vmThread = (id: string, threadStatus: 'done' | 'failed'): TimelineItem => ({
    ...ITEM,
    id,
    title: id,
    conversation: { ...ITEM.conversation!, id, workspace: { agent: 'claude' }, threadStatus },
  });
  renderSidebar({ timelineItems: [vmThread('failed-thread', 'failed'), vmThread('fine-thread', 'done')] });

  const failed = screen.getByRole('img', { name: "The VM thread's last turn failed" });
  expect(failed.closest('[data-item-id]')?.getAttribute('data-item-id')).toBe('failed-thread');
  expect(screen.getAllByRole('img', { name: "The VM thread's last turn failed" })).toHaveLength(1);
});
