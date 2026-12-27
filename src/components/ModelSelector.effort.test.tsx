import { afterEach, describe, expect, it, vi } from 'vitest';
import { useState } from 'react';
import { cleanup, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ModelSelector } from './ModelSelector';
import { effectiveEffort, effortAfterSwitch, effortLabel, resolveModelChoice, withEffort } from '../utils/effort';
import { setDefaultPreference, type ModelPreferences } from '../utils/modelPreferences';
import type { ModelInfo } from '../types';

const NEON: ModelInfo = {
  key: 'agy-cli/gemini-4-neon', name: 'Gemini Neon', provider: 'agy-cli',
  efforts: ['low', 'medium', 'high', 'xhigh'], defaultEffort: 'high',
};
const OPUS: ModelInfo = {
  key: 'claude-cli/opus', name: 'Claude Opus 5.6', provider: 'claude-cli',
  efforts: ['low', 'medium', 'high', 'xhigh', 'max'],
};
const ASTRA: ModelInfo = {
  key: 'codex-cli/gpt-6.3-astra', name: 'GPT-6.3-Astra', provider: 'codex-cli',
  efforts: ['low', 'medium', 'high', 'xhigh', 'max', 'ultra'], defaultEffort: 'low',
};
const GEMMA: ModelInfo = { key: 'mlx/gemma4', name: 'gemma4', provider: 'mlx', local: true };
const models = [NEON, OPUS, ASTRA, GEMMA];

/** A conversation's picker: its model and effort, changed as the app changes them. */
function Harness({ model, effort, favorites = models.map(m => m.key), onEffort = vi.fn(), saved = {}, onSetDefault }: {
  model: string;
  effort?: string;
  favorites?: string[];
  onEffort?: (effort: string | undefined, key: string) => void;
  saved?: Partial<ModelPreferences>;
  onSetDefault?: (key: string, effort?: string) => void;
}) {
  const [preferences, setPreferences] = useState<ModelPreferences>({ defaultModel: '', favoriteModels: favorites, ...saved });
  const [state, setState] = useState({ model, effort });
  return (
    <ModelSelector
      value={state.model}
      effort={state.effort}
      onChange={key => setState(s => ({ model: key, effort: effortAfterSwitch(s.effort ?? resolveModelChoice(s.model, models).effort, models.find(m => m.key === key)) }))}
      onEffortChange={(next, key) => { onEffort(next, key); setState({ model: key, effort: next }); }}
      disabled={false}
      models={models}
      favoriteModels={favorites}
      defaultModel={preferences.defaultModel}
      defaultEffort={preferences.defaultEffort}
      onSetDefault={onSetDefault && ((key, level) => {
        onSetDefault(key, level);
        setPreferences(current => setDefaultPreference(current, key, level));
      })}
    />
  );
}

const trigger = () => screen.getByRole('button', { name: /^Model:/ });
const meter = () => trigger().querySelector('[data-effort]');
const bars = () => [...(meter()?.querySelectorAll('[class*=meterBar]') ?? [])].map(b => b.className.includes('meterBarOn'));

afterEach(cleanup);

describe('effort helpers', () => {
  it('names levels, resolves an old Antigravity key and carries effort only where it fits', () => {
    expect(['low', 'xhigh', 'max', 'minimal'].map(effortLabel)).toEqual(['Low', 'XHigh', 'Max', 'Minimal']);
    expect(resolveModelChoice('agy-cli/gemini-4-neon-xhigh', models)).toEqual({ key: 'agy-cli/gemini-4-neon', effort: 'xhigh' });
    expect(resolveModelChoice('agy-cli/gemini-4-neon', models)).toEqual({ key: 'agy-cli/gemini-4-neon' });
    // Not one of the family's levels: left as it is.
    expect(resolveModelChoice('agy-cli/gemini-4-neon-turbo', models)).toEqual({ key: 'agy-cli/gemini-4-neon-turbo' });
    expect(effectiveEffort(NEON, undefined)).toBe('high');
    expect(effectiveEffort(OPUS, undefined)).toBeUndefined();
    expect(effectiveEffort(GEMMA, 'high')).toBeUndefined();
    expect(effortAfterSwitch('xhigh', OPUS)).toBe('xhigh');
    expect(effortAfterSwitch('ultra', NEON)).toBeUndefined();
    expect(withEffort({ model: 'x', effort: 'low' }, undefined)).toEqual({ model: 'x' });
  });
});

describe('ModelSelector effort', () => {
  it('shows the level as bars filled up to it, all filled at the highest', () => {
    render(<Harness model="agy-cli/gemini-4-neon" effort="xhigh" />);
    expect(trigger().getAttribute('aria-label')).toBe('Model: Gemini Neon, XHigh effort');
    expect(bars()).toEqual([true, true, true, true]);
    cleanup();

    render(<Harness model="codex-cli/gpt-6.3-astra" />);
    // Unset is the model's default: Low, one of six.
    expect(bars()).toEqual([true, false, false, false, false, false]);
    // The lowest level shows its bar, not a label.
    expect(meter()?.textContent).toBe('');
    cleanup();

    render(<Harness model="claude-cli/opus" />);
    // No default is Auto: none filled, and the meter says so over the bars.
    expect(trigger().getAttribute('aria-label')).toBe('Model: Claude Opus 5.6, Auto effort');
    expect(bars()).toEqual([false, false, false, false, false]);
    expect(meter()?.textContent).toBe('Auto');
  });

  it('chooses an effort in the picker\'s last row, with the default marked', async () => {
    const user = userEvent.setup();
    const onEffort = vi.fn();
    render(<Harness model="agy-cli/gemini-4-neon" onEffort={onEffort} />);
    await user.click(trigger());
    const row = screen.getByRole('region', { name: 'Effort' });
    expect(within(row).getByText('The dot marks its default, High.')).toBeTruthy();
    expect(within(row).getByRole('radio', { name: 'High (default)' }).getAttribute('aria-checked')).toBe('true');
    await user.click(within(row).getByRole('radio', { name: 'Low' }));
    expect(onEffort).toHaveBeenCalledWith('low', 'agy-cli/gemini-4-neon');
    // The picker stays open, showing the new level on the row and, once
    // closed, on the button.
    expect(within(row).getByRole('radio', { name: 'Low' }).getAttribute('aria-checked')).toBe('true');
    expect(screen.getByRole('option', { name: /Gemini Neon/ }).textContent).toContain('Low');
    await user.keyboard('{Escape}');
    expect(screen.queryByRole('region', { name: 'Effort' })).toBeNull();
    expect(bars()).toEqual([true, false, false, false]);
  });

  it('offers Auto where the provider names no default, and Auto sends none', async () => {
    const user = userEvent.setup();
    const onEffort = vi.fn();
    render(<Harness model="claude-cli/opus" effort="max" onEffort={onEffort} />);
    await user.click(trigger());
    const row = screen.getByRole('region', { name: 'Effort' });
    expect(within(row).getAllByRole('radio').map(r => r.textContent)).toEqual(['Auto', 'Low', 'Medium', 'High', 'XHigh', 'Max']);
    await user.click(within(row).getByRole('radio', { name: 'Auto' }));
    expect(onEffort).toHaveBeenCalledWith(undefined, 'claude-cli/opus');
  });

  it('says why a local model has no effort, and its button has no bars', async () => {
    const user = userEvent.setup();
    render(<Harness model="mlx/gemma4" />);
    expect(trigger().getAttribute('aria-label')).toBe('Model: gemma4');
    expect(bars()).toEqual([]);
    await user.click(trigger());
    expect(within(screen.getByRole('region', { name: 'Effort' })).getByText('gemma4 runs on your Mac and has no effort setting.')).toBeTruthy();
  });

  it('keeps the effort across a switch when the new model has it, else uses its default', async () => {
    const user = userEvent.setup();
    render(<Harness model="claude-cli/opus" effort="xhigh" />);
    await user.click(trigger());
    await user.click(screen.getByRole('option', { name: /Gemini Neon/ }));
    expect(trigger().getAttribute('aria-label')).toBe('Model: Gemini Neon, XHigh effort');
    await user.click(trigger());
    await user.click(screen.getByRole('option', { name: /GPT-6.3-Astra/ }));
    expect(trigger().getAttribute('aria-label')).toBe('Model: GPT-6.3-Astra, XHigh effort');
    await user.click(trigger());
    await user.click(screen.getByRole('option', { name: /gemma4/ }));
    await user.click(trigger());
    await user.click(screen.getByRole('option', { name: /Gemini Neon/ }));
    expect(trigger().getAttribute('aria-label')).toBe('Model: Gemini Neon, High effort');
  });

  it('reads an old Antigravity favorite as its family at that effort', async () => {
    const user = userEvent.setup();
    const onEffort = vi.fn();
    render(<Harness model="agy-cli/gemini-4-neon-xhigh" favorites={['agy-cli/gemini-4-neon-xhigh']} onEffort={onEffort} />);
    expect(trigger().getAttribute('aria-label')).toBe('Model: Gemini Neon, XHigh effort');
    await user.click(trigger());
    // The family is starred, one row, not four.
    expect(screen.getAllByRole('option').map(o => o.textContent)).toEqual([expect.stringContaining('Gemini Neon')]);
    expect(screen.getByRole('button', { name: 'Remove Gemini Neon from favorites' })).toBeTruthy();
    await user.click(within(screen.getByRole('region', { name: 'Effort' })).getByRole('radio', { name: 'Medium' }));
    expect(onEffort).toHaveBeenCalledWith('medium', 'agy-cli/gemini-4-neon');
  });

  it('makes the chosen model and effort the default, then says it is', async () => {
    const user = userEvent.setup();
    const onSetDefault = vi.fn();
    render(<Harness model="claude-cli/opus" saved={{ defaultModel: 'agy-cli/gemini-4-neon', defaultEffort: 'xhigh' }} onSetDefault={onSetDefault} />);
    await user.click(trigger());
    // The saved pair shows on the default's row while another model is chosen.
    expect(screen.getByRole('img', { name: 'Default model, XHigh effort' })).toBeTruthy();
    expect(screen.getByRole('option', { name: /Gemini Neon/ }).textContent).toContain('XHigh');

    const row = screen.getByRole('region', { name: 'Effort' });
    await user.click(within(row).getByRole('radio', { name: 'Max' }));
    await user.click(within(row).getByRole('button', { name: 'Set Claude Opus 5.6 at Max as default' }));
    expect(onSetDefault).toHaveBeenLastCalledWith('claude-cli/opus', 'max');
    expect(within(row).getByRole('status').textContent).toBe('Default');
    expect(within(row).queryByRole('button')).toBeNull();
    expect(within(row).getByRole('radio', { name: 'Max (default)' })).toBeTruthy();
    expect(within(row).getByText('The dot marks your default, Max.')).toBeTruthy();
    expect(screen.getByRole('img', { name: 'Default model, Max effort' })).toBeTruthy();

    // Another level offers it again, and the dot stays on the saved one. Auto clears it.
    await user.click(within(row).getByRole('radio', { name: 'Auto' }));
    expect(within(row).getByRole('status').textContent).toBe('');
    expect(within(row).getByRole('radio', { name: 'Max (default)' })).toBeTruthy();
    await user.click(within(row).getByRole('button', { name: 'Set Claude Opus 5.6 at Auto as default' }));
    expect(onSetDefault).toHaveBeenLastCalledWith('claude-cli/opus', undefined);
    expect(within(row).getByRole('radio', { name: 'Auto (default)' })).toBeTruthy();

    // Focus stayed in the picker, so Escape closes it.
    await user.keyboard('{Escape}');
    expect(screen.queryByRole('region', { name: 'Effort' })).toBeNull();
  });

  it('takes the chosen effort from the chosen model\'s row, and none from another\'s', async () => {
    const user = userEvent.setup();
    const onSetDefault = vi.fn();
    render(<Harness model="claude-cli/opus" effort="low" saved={{ defaultModel: 'mlx/gemma4' }} onSetDefault={onSetDefault} />);
    await user.click(trigger());
    // Changed with the picker open: the row's button must not save the old one.
    await user.click(screen.getByRole('radio', { name: 'High' }));
    await user.click(screen.getByRole('button', { name: 'Set Claude Opus 5.6 as default' }));
    expect(onSetDefault).toHaveBeenLastCalledWith('claude-cli/opus', 'high');
    await user.click(screen.getByRole('button', { name: 'Set Gemini Neon as default' }));
    expect(onSetDefault).toHaveBeenLastCalledWith('agy-cli/gemini-4-neon', undefined);
    // The chat's own choice hasn't moved.
    expect(trigger().getAttribute('aria-label')).toBe('Model: Claude Opus 5.6, High effort');
  });

  it('shows a saved effort the model does not take as the model\'s own default', async () => {
    const user = userEvent.setup();
    render(<Harness model="agy-cli/gemini-4-neon" saved={{ defaultModel: 'agy-cli/gemini-4-neon', defaultEffort: 'ultra' }} onSetDefault={vi.fn()} />);
    await user.click(trigger());
    expect(screen.getByRole('radio', { name: 'High (default)' })).toBeTruthy();
    expect(screen.getByRole('img', { name: 'Default model, High effort' })).toBeTruthy();
    expect(screen.getByRole('status').textContent).toBe('Default');
  });

  it('shows no effort where the caller has none to set', async () => {
    const user = userEvent.setup();
    render(<ModelSelector value="agy-cli/gemini-4-neon" onChange={vi.fn()} disabled={false} models={models} />);
    expect(trigger().getAttribute('aria-label')).toBe('Model: Gemini Neon');
    await user.click(trigger());
    expect(screen.queryByRole('region', { name: 'Effort' })).toBeNull();
  });
});
