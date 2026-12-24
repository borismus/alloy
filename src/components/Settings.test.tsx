import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import packageInfo from '../../package.json';
import { ThemeProvider } from '../theme';
import { vaultService } from '../services/vault';
import { Settings } from './Settings';

beforeEach(() => {
  window.matchMedia = vi.fn().mockReturnValue({
    matches: false,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  });
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
    ok: true,
    json: async () => ({
      currentHost: 'legomenon',
      scheduledTaskRunner: 'smusmini',
      schedulerActive: false,
    }),
  }));
});

afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('shows one recovery instruction for the affected provider on this server', async () => {
  vi.mocked(fetch).mockResolvedValueOnce(Response.json({
    currentHost: 'smusmini',
    providers: [{ id: 'work-claude', needsLogin: true }, { id: 'other', needsLogin: false }],
  }));
  render(<ThemeProvider><Settings onClose={vi.fn()} vaultPath="/" externalEditor="system" onExternalEditorChange={vi.fn()} /></ThemeProvider>);
  expect(await screen.findByText('work-claude needs a login')).toBeTruthy();
  expect(screen.getAllByText('claude setup-token')).toHaveLength(1);
  expect(screen.queryByText('other needs a login')).toBeNull();
});

it('shows agy login recovery instructions for an agy provider', async () => {
  vi.mocked(fetch).mockResolvedValueOnce(Response.json({
    currentHost: 'smusmini',
    providers: [{ id: 'agy-cli', adapter: 'agy', needsLogin: true }],
  }));
  render(<ThemeProvider><Settings onClose={vi.fn()} vaultPath="/" externalEditor="system" onExternalEditorChange={vi.fn()} /></ThemeProvider>);
  expect(await screen.findByText('agy-cli needs a login')).toBeTruthy();
  expect(screen.getByText('agy login')).toBeTruthy();
  expect(screen.queryByText('claude setup-token')).toBeNull();
});

it('shows the current Alloy version in Updates', async () => {
  render(
    <ThemeProvider>
      <Settings
        onClose={vi.fn()}
        vaultPath="/tmp/alloy-vault"
        externalEditor="system"
        onExternalEditorChange={vi.fn()}
      />
    </ThemeProvider>
  );

  expect(screen.getByText(packageInfo.version).textContent).toBe(packageInfo.version);
  await screen.findByText(/Scheduled tasks run on/);
});

it('explains, without alarm, that no machine runs scheduled tasks yet', async () => {
  vi.mocked(fetch).mockResolvedValueOnce({
    ok: true,
    json: async () => ({ currentHost: 'legomenon', schedulerActive: true }),
  } as Response);
  render(
    <ThemeProvider>
      <Settings
        onClose={vi.fn()}
        vaultPath="/tmp/alloy-vault"
        externalEditor="system"
        onExternalEditorChange={vi.fn()}
      />
    </ThemeProvider>
  );

  const explanation = await screen.findByText(/No machine is set to run scheduled tasks yet/);
  expect(explanation.textContent).toContain('runs once');
  // The default state is not an error.
  expect(explanation.closest('.settings-warning')).toBeNull();
  expect(screen.getByRole('button', { name: 'Run scheduled tasks on this machine' })).toBeTruthy();
});

it('shows the shared runner assignment and can assign the current server', async () => {
  const update = vi.spyOn(vaultService, 'updateConfigValue').mockResolvedValue();
  const user = userEvent.setup();
  render(
    <ThemeProvider>
      <Settings
        onClose={vi.fn()}
        vaultPath="/tmp/alloy-vault"
        externalEditor="system"
        onExternalEditorChange={vi.fn()}
      />
    </ThemeProvider>
  );

  expect((await screen.findByText(/Scheduled tasks run on/)).textContent).toContain('smusmini');
  expect(screen.getByText(/You're connected to/).textContent).toContain('legomenon');
  await user.click(screen.getByRole('button', { name: 'Run scheduled tasks on this machine' }));

  await waitFor(() => expect(update).toHaveBeenCalledWith('scheduledTaskRunner', 'legomenon'));
  expect(screen.getByText(/This machine/).textContent).toContain('legomenon');
  expect(screen.getByText(/It can take up to a minute to start/)).toBeTruthy();
});
