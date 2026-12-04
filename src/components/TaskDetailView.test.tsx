import { cleanup, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TaskProvider } from '../contexts/TaskContext';
import type { ModelInfo, ScheduledTask } from '../types';
import { TaskDetailView } from './TaskDetailView';

const vaultMock = vi.hoisted(() => ({ updateTask: vi.fn() }));
vi.mock('../services/vault', () => ({
  vaultService: { updateTask: vaultMock.updateTask },
}));

const models: ModelInfo[] = [
  { key: 'mlx-local/Qwen', name: 'Qwen 3.6 27B', provider: 'mlx-local', local: true },
  { key: 'openrouter/openai/gpt-5.4-mini', name: 'GPT-5.4 Mini', provider: 'openrouter' },
];

const task: ScheduledTask = {
  id: 'task-1',
  created: '2026-08-01T08:00:00Z',
  updated: '2026-08-02T08:00:00Z',
  title: 'Morning report',
  model: 'mlx-local/Qwen',
  enabled: true,
  email: true,
  prompt: 'Prepare the report',
  schedule: { cron: '0 8 * * *', timezone: 'UTC' },
  lastRunAt: '2026-08-02T08:00:00Z',
  lastDeliveredAt: '2026-08-01T08:00:00Z',
  history: [
    {
      timestamp: '2026-08-02T08:00:00Z',
      result: 'error',
      reasoning: '',
      runner: 'smusmini',
      error: 'Model host is offline',
    },
    {
      timestamp: '2026-08-01T08:00:00Z',
      result: 'completed',
      reasoning: 'Yesterday report',
      runner: 'smusmini',
      usage: { inputTokens: 10, outputTokens: 20, connectionRetries: 1 },
    },
  ],
  messages: [
    {
      role: 'assistant',
      timestamp: '2026-08-01T08:00:00Z',
      content: 'Yesterday report',
    },
  ],
};

beforeEach(() => {
  vaultMock.updateTask.mockReset();
  vaultMock.updateTask.mockImplementation(async (
    _id: string,
    update: (fresh: ScheduledTask) => ScheduledTask,
  ) => update({ ...task }));
});

afterEach(cleanup);

describe('TaskDetailView failure state', () => {
  it('shows the latest error prominently and expands it ahead of an older delivery', () => {
    render(
      <TaskProvider tasks={[task]}>
        <TaskDetailView
          task={task}
          availableModels={[]}
          onRunComplete={vi.fn()}
          onAskAbout={vi.fn()}
          onTaskUpdated={vi.fn()}
        />
      </TaskProvider>,
    );

    const alert = screen.getByRole('alert');
    expect(alert.textContent).toContain('Latest run failed');
    expect(alert.textContent).toContain('Model host is offline');

    const failedBadge = screen.getByText('Error');
    expect(failedBadge.closest('button')?.getAttribute('aria-expanded')).toBe('true');
    const completedBadge = screen.getByText('Completed');
    expect(completedBadge.closest('button')?.getAttribute('aria-expanded')).toBe('false');

    expect(screen.getAllByText('Runner: smusmini')).toHaveLength(2);
    expect(screen.getByText('Recovered after 1 connection retry')).toBeTruthy();
    expect(screen.getByTitle('Delivered results and failure alerts are emailed via Resend'))
      .toBeTruthy();
  });

  it('opens provider settings from a classified login failure', async () => {
    const failed: ScheduledTask = { ...task, history: [{ ...task.history![0], failureKind: 'provider_login_required' }] };
    const openSettings = vi.fn();
    render(
      <TaskProvider tasks={[failed]}>
        <TaskDetailView task={failed} availableModels={[]} onRunComplete={vi.fn()} onAskAbout={vi.fn()}
          onTaskUpdated={vi.fn()} onOpenSettings={openSettings} />
      </TaskProvider>
    );
    await userEvent.setup().click(screen.getByRole('button', { name: 'Open provider settings' }));
    expect(openSettings).toHaveBeenCalledOnce();
  });

  it('lets a failed run show the reasoning the model streamed before failing', async () => {
    const failed: ScheduledTask = {
      ...task,
      history: [
        { ...task.history![0], partialReasoning: 'Summing the week of transactions…' },
        task.history![1],
      ],
    };
    render(
      <TaskProvider tasks={[failed]}>
        <TaskDetailView
          task={failed}
          availableModels={[]}
          onRunComplete={vi.fn()}
          onAskAbout={vi.fn()}
          onTaskUpdated={vi.fn()}
        />
      </TaskProvider>,
    );

    const toggle = screen.getByRole('button', { name: /Incomplete reasoning/ });
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    await userEvent.click(toggle);
    expect(toggle.getAttribute('aria-expanded')).toBe('true');
    expect(screen.getByText('Summing the week of transactions…')).toBeTruthy();
  });
});

describe('TaskDetailView configuration controls', () => {
  it('changes the task model through the shared searchable picker', async () => {
    const user = userEvent.setup();
    const onTaskUpdated = vi.fn();
    render(
      <TaskProvider tasks={[task]}>
        <TaskDetailView
          task={task}
          availableModels={models}
          favoriteModels={['openrouter/openai/gpt-5.4-mini']}
          defaultModel="mlx-local/Qwen"
          onRunComplete={vi.fn()}
          onAskAbout={vi.fn()}
          onTaskUpdated={onTaskUpdated}
        />
      </TaskProvider>,
    );

    const modelRow = screen.getByText('Model', { selector: '.task-field-label' }).closest('.task-model-row');
    expect(modelRow).not.toBeNull();
    await user.click(within(modelRow as HTMLElement).getByRole('button', { name: 'Model: Qwen 3.6 27B' }));
    const search = await screen.findByRole('searchbox', { name: 'Search models' });
    await user.type(search, 'GPT-5.4 Mini');
    await user.click(await screen.findByRole('option', { name: /GPT-5.4 Mini/ }));

    await waitFor(() => expect(onTaskUpdated).toHaveBeenCalledTimes(1));
    expect(vaultMock.updateTask).toHaveBeenCalledWith(task.id, expect.any(Function));
    const updated = onTaskUpdated.mock.calls[0][0] as ScheduledTask;
    expect(updated.model).toBe('openrouter/openai/gpt-5.4-mini');
    expect(updated.email).toBe(true);
    expect(updated.history).toEqual(task.history);
    expect(updated.updated).not.toBe(task.updated);
  });

  it('toggles task email delivery without changing the rest of its config', async () => {
    const user = userEvent.setup();
    const onTaskUpdated = vi.fn();
    render(
      <TaskProvider tasks={[task]}>
        <TaskDetailView
          task={task}
          availableModels={models}
          onRunComplete={vi.fn()}
          onAskAbout={vi.fn()}
          onTaskUpdated={onTaskUpdated}
        />
      </TaskProvider>,
    );

    const emailSwitch = screen.getByRole('switch', { name: 'Email task results' });
    expect((emailSwitch as HTMLInputElement).checked).toBe(true);
    await user.click(emailSwitch);

    await waitFor(() => expect(onTaskUpdated).toHaveBeenCalledTimes(1));
    const updated = onTaskUpdated.mock.calls[0][0] as ScheduledTask;
    expect(updated.email).toBe(false);
    expect(updated.model).toBe(task.model);
    expect(updated.schedule).toEqual(task.schedule);
    expect(updated.history).toEqual(task.history);
  });

  it('disables the schedule from the switch next to email and bumps `updated`', async () => {
    const user = userEvent.setup();
    const onTaskUpdated = vi.fn();
    render(
      <TaskProvider tasks={[task]}>
        <TaskDetailView
          task={task}
          availableModels={models}
          onRunComplete={vi.fn()}
          onAskAbout={vi.fn()}
          onTaskUpdated={onTaskUpdated}
        />
      </TaskProvider>,
    );

    const scheduleSwitch = screen.getByRole('switch', { name: 'Run this task on its schedule' });
    expect((scheduleSwitch as HTMLInputElement).checked).toBe(true);
    // Both binary flags share one row.
    expect(scheduleSwitch.closest('.task-model-row'))
      .toBe(screen.getByRole('switch', { name: 'Email task results' }).closest('.task-model-row'));

    await user.click(scheduleSwitch);

    await waitFor(() => expect(onTaskUpdated).toHaveBeenCalledTimes(1));
    const updated = onTaskUpdated.mock.calls[0][0] as ScheduledTask;
    expect(updated.enabled).toBe(false);
    expect(updated.email).toBe(task.email);
    expect(updated.updated).not.toBe(task.updated);
  });

  it('marks a disabled task as paused in the schedule card', () => {
    render(
      <TaskProvider tasks={[{ ...task, enabled: false }]}>
        <TaskDetailView
          task={{ ...task, enabled: false }}
          availableModels={models}
          onRunComplete={vi.fn()}
          onAskAbout={vi.fn()}
          onTaskUpdated={vi.fn()}
        />
      </TaskProvider>,
    );

    expect(document.querySelector('.task-schedule-card.paused')).not.toBeNull();
    expect(screen.getByText('Paused', { selector: '.task-next-run.paused span' })).toBeTruthy();
    expect(screen.getByText(/won't run on its schedule/)).toBeTruthy();
    // Said once on the page, in one word: no "Disabled" anywhere.
    expect(screen.queryByText(/disabled/i)).toBeNull();
  });
});

describe('TaskDetailView run now', () => {
  it('sits with the run history, not in the header', () => {
    render(
      <TaskProvider tasks={[task]}>
        <TaskDetailView
          task={task}
          availableModels={models}
          onRunComplete={vi.fn()}
          onAskAbout={vi.fn()}
          onTaskUpdated={vi.fn()}
        />
      </TaskProvider>,
    );

    const runNow = screen.getByRole('button', { name: 'Run now' });
    expect(runNow.closest('.item-header')).toBeNull();
    expect(runNow.closest('.task-history-section')).not.toBeNull();
  });

  const renderAndRun = async (message: string) => {
    render(
      <TaskProvider tasks={[task]}>
        <TaskDetailView
          task={task}
          availableModels={models}
          onRunComplete={vi.fn()}
          onAskAbout={vi.fn()}
          onTaskUpdated={vi.fn()}
        />
      </TaskProvider>,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Run now' }));
    return screen.findByText(message, { exact: false });
  };

  it('shows a run started elsewhere as running', () => {
    const heartbeatAt = new Date(Date.now() - 60 * 1000).toISOString();
    render(
      <TaskProvider tasks={[task]}>
        <TaskDetailView
          task={{ ...task, running: { host: 'smusmini', startedAt: heartbeatAt, heartbeatAt } }}
          availableModels={models}
          onRunComplete={vi.fn()}
          onAskAbout={vi.fn()}
          onTaskUpdated={vi.fn()}
        />
      </TaskProvider>,
    );

    const button = screen.getByRole('button', { name: 'Running…' });
    expect(button.hasAttribute('disabled') || button.getAttribute('aria-disabled') === 'true' || button.hasAttribute('data-disabled')).toBe(true);
  });

  it('shows why the server refused the run', async () => {
    vi.spyOn(globalThis, 'fetch').mockResolvedValueOnce(new Response(
      JSON.stringify({ result: 'error', response: '', error: 'task task-1 is already running' }),
      { status: 500, headers: { 'Content-Type': 'application/json' } },
    ));
    vi.spyOn(console, 'error').mockImplementation(() => {});

    expect((await renderAndRun('Couldn’t run the task: task task-1 is already running')).getAttribute('role')).toBe('alert');
    vi.restoreAllMocks();
  });

  it('says the run continues when the connection drops', async () => {
    vi.spyOn(globalThis, 'fetch').mockRejectedValueOnce(new TypeError('Load failed'));
    vi.spyOn(console, 'error').mockImplementation(() => {});

    expect((await renderAndRun('The run continues there')).getAttribute('role')).toBe('alert');
    vi.restoreAllMocks();
  });
});
