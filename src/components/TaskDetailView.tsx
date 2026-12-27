import { useCallback, useMemo, useState } from 'react';
import * as yaml from 'js-yaml';
import { ScheduledTask, ModelInfo } from '../types';
import { vaultService } from '../services/vault';
import { useTaskContext } from '../contexts/TaskContext';
import { getApiBase, getAuthHeadersForApi } from '../services/server-streaming';
import { ItemHeader } from './ItemHeader';
import { MarkdownContent } from './MarkdownContent';
import { ThinkingDisclosure } from './ThinkingDisclosure';
import { AiEditPanel } from './AiEditPanel';
import { ModelSelector } from './ModelSelector';
import { Button as AriaButton } from 'react-aria-components';
import { Badge, Button, LockIcon, Switch, type BadgeTone } from './ui';
import { describeTaskSchedule, parseTaskCron } from '../utils/taskSchedule';
import { providerLabel, isLocalModel } from '../utils/models';
import { effortAfterSwitch, resolveModelChoice, withEffort } from '../utils/effort';
import { useRunningTaskIds } from '../hooks/useRunningTaskIds';
import { useProviderLocalities } from '../contexts/ProviderLocalityContext';
import './TaskDetailView.css';

// The editable config subset shown/diffed in the AI edit composer. Run history,
// ids, timestamps and delivered messages are deliberately excluded so the model
// can't touch them.
function taskEditPrompt(currentConfig: string): string {
  return `You are editing a scheduled task's configuration based on the user's instruction.

CURRENT CONFIG (YAML):
${currentConfig}

Return YAML for the updated config. You may return only the fields that change — any field you omit keeps its current value.

FIELDS:
- title: short human label (string)
- model: the model that runs the task, in "provider/model-id" form (string)
- enabled: whether the task runs (boolean)
- email: whether delivered results are emailed (boolean). Set false to stop emailing.
- prompt: the instruction the task runs on each schedule (string)
- schedule.cron: standard 5-field cron expression (string)
- schedule.timezone: IANA timezone, e.g. "America/New_York" (string)
- trigger.condition: optional delivery gate — results are surfaced only when this natural-language condition is met. Set "trigger: null" to remove it and deliver every run.

RULES:
- Return ONLY valid YAML — no code fences, no commentary.
- When changing the schedule, output a valid cron expression that matches the request.`;
}

// Fields the AI composer may change, in a stable key order for a clean diff.
function taskConfigSubset(task: ScheduledTask): Record<string, unknown> {
  const subset: Record<string, unknown> = {
    title: task.title,
    model: task.model,
    enabled: task.enabled,
  };
  if (task.email !== undefined) subset.email = task.email;
  subset.prompt = task.prompt;
  subset.schedule = { cron: task.schedule.cron, timezone: task.schedule.timezone };
  if (task.trigger) subset.trigger = { condition: task.trigger.condition };
  return subset;
}

interface TaskDetailViewProps {
  task: ScheduledTask;
  availableModels: ModelInfo[];

  onRunComplete: () => void;
  onOpenSettings?: () => void;
  onAskAbout: (task: ScheduledTask) => void;
  onTaskUpdated: (task: ScheduledTask) => void;
  onBack?: () => void;
  canGoBack?: boolean;
  onClose?: () => void;
  favoriteModels?: string[];
  onToggleFavorite?: (modelKey: string) => void;
  onSetDefault?: (modelKey: string, effort?: string) => void;
  defaultModel?: string;
  defaultEffort?: string;
}

function formatCost(cost: number): string {
  return cost < 0.01 ? cost.toFixed(4) : cost.toFixed(2);
}

// js-yaml's default schema parses ISO timestamps into Date objects, so a run's
// `timestamp` may be a Date or a string at runtime. Normalize to a stable string
// so it works as a Map key / accordion key (Date instances never match by ===).
function tsKey(timestamp: unknown): string {
  return timestamp instanceof Date ? timestamp.toISOString() : String(timestamp);
}

function formatDate(timestamp: string): string {
  return new Date(timestamp).toLocaleString('en-US', {
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    minute: '2-digit',
  });
}

const RESULT_TONE: Record<string, BadgeTone> = {
  completed: 'accent',
  triggered: 'success',
  skipped: 'neutral',
  error: 'danger',
};

function resultLabel(result: string): string {
  return result === 'completed' ? 'Completed'
    : result === 'triggered' ? 'Triggered'
    : result === 'skipped' ? 'Skipped' : 'Error';
}

// One-line plain-text gist of a run's output for the collapsed row: first
// non-empty line, stripped of leading markdown markers and inline formatting.
function oneLineSummary(text: string): string {
  const first = text.split('\n').map(line => line.trim()).find(Boolean) ?? '';
  return first
    .replace(/^#{1,6}\s*/, '')
    .replace(/^[-*+]\s+/, '')
    .replace(/[*_`>#]/g, '')
    .replace(/\s+/g, ' ')
    .trim();
}

// Map of delivered content (assistant messages) keyed by normalized timestamp,
// used to render a run's full output and to pick the default-open entry.
function deliveredMap(task: ScheduledTask): Map<string, string> {
  const map = new Map<string, string>();
  for (const message of task.messages ?? []) {
    if (message.role === 'assistant') map.set(tsKey(message.timestamp), message.content);
  }
  return map;
}

export function TaskDetailView({
  task,
  availableModels,
  onRunComplete,
  onOpenSettings,
  onAskAbout,
  onTaskUpdated,
  onBack,
  canGoBack = false,
  onClose,
  favoriteModels,
  onToggleFavorite,
  onSetDefault,
  defaultModel,
  defaultEffort,
}: TaskDetailViewProps) {
  const modelInfo = availableModels.find(m => m.key === task.model);
  const modelProvider = providerLabel(modelInfo?.provider, task.model);
  const providerLocalities = useProviderLocalities();
  const modelIsLocal = isLocalModel(task.model, providerLocalities, availableModels);
  // Unknown = not in the reachable list AND not a known-local provider (mlx is
  // expected to be offline sometimes, so don't flag it Unavailable).
  const modelIsKnown = modelInfo !== undefined || modelIsLocal;
  const { activeRuns, markRunning, markDone } = useTaskContext();
  const [isRunning, setIsRunning] = useState(false);
  const [isToggling, setIsToggling] = useState(false);
  const [updatingField, setUpdatingField] = useState<'model' | 'email' | null>(null);
  const [configUpdateError, setConfigUpdateError] = useState<string | null>(null);
  const [runError, setRunError] = useState<string | null>(null);
  const schedule = useMemo(() => describeTaskSchedule(task), [task]);
  // The vault marker covers runs started elsewhere (another device, the
  // schedule); `activeRuns` covers the moment before this tap's marker syncs.
  const markedRunning = useRunningTaskIds(useMemo(() => [task], [task])).has(task.id);
  const isChecking = activeRuns.includes(task.id) || isRunning || markedRunning;

  const deliveredByTimestamp = useMemo(() => deliveredMap(task), [task]);
  const history = task.history ?? [];
  const hasDelivered = deliveredByTimestamp.size > 0;
  const latestError = history[0]?.result === 'error'
    ? (history[0].error?.trim() || history[0].reasoning?.trim() || 'Task execution failed')
    : null;

  // Default-open the newest delivered run (the "latest result"), falling back to
  // the newest run overall. Reactive (not a mount-time snapshot) so it lands on
  // the right entry once the task's history/messages hydrate.
  const defaultOpenKey = useMemo<string | null>(() => {
    // A fresh failure outranks an older delivered result: opening the task must
    // show why it failed instead of expanding a stale success underneath it.
    if (history[0]?.result === 'error') {
      return `${tsKey(history[0].timestamp)}-0`;
    }
    for (let i = 0; i < history.length; i++) {
      if (deliveredByTimestamp.has(tsKey(history[i].timestamp))) {
        return `${tsKey(history[i].timestamp)}-${i}`;
      }
    }
    return history.length ? `${tsKey(history[0].timestamp)}-0` : null;
  }, [history, deliveredByTimestamp]);

  // `undefined` = user hasn't touched the accordion yet → use the default.
  const [override, setOverride] = useState<string | null | undefined>(undefined);
  const expandedKey = override !== undefined ? override : defaultOpenKey;

  const totalCost = useMemo(() => {
    let cost = 0;
    let counted = 0;
    const countedTimestamps = new Set<string>();
    for (const attempt of task.history ?? []) {
      if (attempt.usage?.cost !== undefined) {
        cost += attempt.usage.cost;
        counted++;
        countedTimestamps.add(tsKey(attempt.timestamp));
      }
    }
    for (const message of task.messages ?? []) {
      if (message.role === 'assistant' && message.usage?.cost !== undefined && !countedTimestamps.has(tsKey(message.timestamp))) {
        cost += message.usage.cost;
        counted++;
      }
    }
    return counted > 0 ? cost : undefined;
  }, [task.history, task.messages]);

  const handleRunNow = async () => {
    setIsRunning(true);
    setRunError(null);
    markRunning(task.id);
    // The server finishes the run even if this request drops (a proxy timeout,
    // a phone going to sleep), and its result reaches the history via the vault.
    const lostConnection = 'Lost the connection to the server. The run continues there, and its result will appear in the history.';
    try {
      const response = await fetch(`${getApiBase()}/api/tasks/${task.id}/run`, {
        method: 'POST',
        headers: getAuthHeadersForApi(),
      });
      if (!response.ok) {
        console.error(`Task run failed: HTTP ${response.status}`);
        const body = await response.json().catch(() => null) as { error?: string } | null;
        setRunError(body?.error ? `Couldn’t run the task: ${body.error}` : lostConnection);
      }
      onRunComplete();
    } catch (error) {
      console.error('Failed to run task:', error);
      setRunError(lostConnection);
    } finally {
      markDone(task.id);
      setIsRunning(false);
    }
  };

  const handleToggleEnabled = async (enabled: boolean) => {
    setIsToggling(true);
    try {
      const updated = await vaultService.updateTask(task.id, fresh => ({
        ...fresh,
        enabled,
        updated: new Date().toISOString(),
      }));
      if (updated) onTaskUpdated(updated);
    } catch (error) {
      console.error('Failed to toggle task:', error);
    } finally {
      setIsToggling(false);
    }
  };

  const updateTaskField = useCallback(async (
    field: 'model' | 'email',
    update: (fresh: ScheduledTask) => ScheduledTask,
  ) => {
    if (updatingField !== null) return;
    setUpdatingField(field);
    setConfigUpdateError(null);
    try {
      const updated = await vaultService.updateTask(task.id, fresh => ({
        ...update(fresh),
        updated: new Date().toISOString(),
      }));
      if (!updated) throw new Error('Task not found');
      onTaskUpdated(updated);
    } catch (error) {
      console.error(`Failed to update task ${field}:`, error);
      setConfigUpdateError(`Couldn’t save the task’s ${field}. Try again.`);
    } finally {
      setUpdatingField(null);
    }
  }, [onTaskUpdated, task.id, updatingField]);

  const handleModelChange = useCallback((model: string) => {
    if (model === task.model) return;
    // The effort carries over when the new model has it; else its default.
    const chosen = task.effort ?? resolveModelChoice(task.model, availableModels).effort;
    const effort = effortAfterSwitch(chosen, availableModels.find(m => m.key === model));
    void updateTaskField('model', fresh => withEffort({ ...fresh, model }, effort));
  }, [task.model, task.effort, availableModels, updateTaskField]);

  const handleEffortChange = useCallback((effort: string | undefined, model: string) => {
    void updateTaskField('model', fresh => withEffort({ ...fresh, model }, effort));
  }, [updateTaskField]);

  const handleEmailChange = useCallback((email: boolean) => {
    void updateTaskField('email', fresh => ({ ...fresh, email }));
  }, [updateTaskField]);

  // AI edit: diff the editable config subset (as YAML), then merge the confirmed
  // values back into the fresh task, preserving history/messages/ids.
  const getTaskConfig = useCallback(
    () => yaml.dump(taskConfigSubset(task), { lineWidth: -1 }),
    [task],
  );
  // The model may return only the fields that change; merge its (possibly
  // partial) patch onto the current config to get the resolved full config.
  // This is what we BOTH diff against and apply, so the two never disagree.
  const resolveTaskConfig = useCallback((raw: string): string => {
    const current = taskConfigSubset(task);
    let patch: Record<string, unknown> = {};
    try {
      const parsed = yaml.load(raw);
      if (parsed && typeof parsed === 'object') patch = parsed as Record<string, unknown>;
    } catch {
      // Unparseable output → empty patch → diff shows no change.
    }

    const curSchedule = current.schedule as { cron: string; timezone: string };
    const patchSchedule = (patch.schedule as { cron?: unknown; timezone?: unknown }) ?? {};

    // Build in canonical key order for a stable, minimal diff.
    const merged: Record<string, unknown> = {
      title: typeof patch.title === 'string' ? patch.title : current.title,
      model: typeof patch.model === 'string' ? patch.model : current.model,
      enabled: typeof patch.enabled === 'boolean' ? patch.enabled : current.enabled,
    };
    // email: an explicit boolean sets it; `null` removes it; absent keeps current.
    if ('email' in patch) {
      if (typeof patch.email === 'boolean') merged.email = patch.email;
    } else if (current.email !== undefined) {
      merged.email = current.email;
    }
    merged.prompt = typeof patch.prompt === 'string' ? patch.prompt : current.prompt;
    merged.schedule = {
      cron: typeof patchSchedule.cron === 'string' ? patchSchedule.cron : curSchedule.cron,
      timezone: typeof patchSchedule.timezone === 'string' ? patchSchedule.timezone : curSchedule.timezone,
    };
    // trigger: a condition sets it; `null`/absent-condition removes it; absent keeps current.
    if ('trigger' in patch) {
      const cond = (patch.trigger as { condition?: unknown } | null)?.condition;
      if (typeof cond === 'string' && cond.trim()) merged.trigger = { condition: cond.trim() };
    } else if (current.trigger) {
      merged.trigger = current.trigger;
    }
    return yaml.dump(merged, { lineWidth: -1 });
  }, [task]);

  // Receives the already-resolved full config (see resolveTaskConfig).
  const applyTaskEdit = useCallback(async (resolvedYaml: string) => {
    let parsed: Record<string, unknown>;
    try {
      parsed = (yaml.load(resolvedYaml) as Record<string, unknown>) ?? {};
    } catch {
      throw new Error('The proposed config is not valid YAML.');
    }
    if (typeof parsed !== 'object') throw new Error('The proposed config is not valid YAML.');

    const schedule = (parsed.schedule as { cron?: unknown; timezone?: unknown }) ?? {};
    const cron = typeof schedule.cron === 'string' ? schedule.cron.trim() : '';
    const timezone = typeof schedule.timezone === 'string' && schedule.timezone.trim()
      ? schedule.timezone.trim()
      : task.schedule.timezone;
    if (!cron) throw new Error('schedule.cron is required.');
    try {
      parseTaskCron(cron, timezone);
    } catch (error) {
      const detail = error instanceof Error ? error.message : 'Invalid schedule.';
      throw new Error(`Invalid cron expression: "${cron}". ${detail}`);
    }

    const triggerCondition = (parsed.trigger as { condition?: unknown })?.condition;

    const updated = await vaultService.updateTask(task.id, fresh => {
      const next: ScheduledTask = {
        ...fresh,
        title: typeof parsed.title === 'string' ? parsed.title : fresh.title,
        model: typeof parsed.model === 'string' ? parsed.model : fresh.model,
        enabled: typeof parsed.enabled === 'boolean' ? parsed.enabled : fresh.enabled,
        prompt: typeof parsed.prompt === 'string' ? parsed.prompt : fresh.prompt,
        schedule: { cron, timezone },
        updated: new Date().toISOString(),
      };
      if (typeof parsed.email === 'boolean') next.email = parsed.email;
      else delete next.email;
      if (typeof triggerCondition === 'string' && triggerCondition.trim()) {
        next.trigger = { condition: triggerCondition.trim() };
      } else {
        delete next.trigger;
      }
      return next;
    });
    if (updated) onTaskUpdated(updated);
  }, [task.id, task.schedule.timezone, onTaskUpdated]);
  const canAiEdit = !!(defaultModel && availableModels.length > 0);

  // Accordion: open this run (collapsing any other), or close it if already open.
  const toggleRunExpanded = (key: string) => {
    setOverride(prev => {
      const current = prev !== undefined ? prev : defaultOpenKey;
      return current === key ? null : key;
    });
  };

  return (
    <div className="task-detail-view">
      <ItemHeader
        title={task.title || 'Untitled task'}
        onBack={onBack}
        canGoBack={canGoBack}
        onClose={onClose}
      />

      <div className="task-detail-content">
        {latestError && (
          <div className="task-failure-banner" role="alert">
            <strong>Latest run failed</strong>
            <span>{latestError}</span>
            {history[0]?.failureKind === 'provider_login_required' && onOpenSettings && (
              <Button variant="secondary" size="small" onPress={onOpenSettings}>Open provider settings</Button>
            )}
          </div>
        )}

        {/* 1 — Config summary: schedule, model, email. Above the run history. */}
        <section className="task-config-section">
          <div className={`task-schedule-card ${schedule.invalid ? 'invalid' : ''} ${task.enabled ? '' : 'paused'}`}>
            <div className="task-schedule-card-header">
              <div className="task-schedule-description">{schedule.description}</div>
              <Badge tone={task.trigger ? 'success' : 'accent'}>
                {task.trigger ? 'Conditional' : 'Every run'}
              </Badge>
            </div>
            <div className="task-schedule-technical">
              <span>{schedule.timezone}</span>
              <span aria-hidden="true">·</span>
              <code>{schedule.raw}</code>
            </div>
            {!task.enabled ? (
              <div className="task-next-run paused">
                <span>Paused</span>It won&apos;t run on its schedule. Run now still works.
              </div>
            ) : schedule.nextRun && (
              <div className="task-next-run"><span>Next</span>{schedule.nextRun}</div>
            )}
          </div>
          <div className="task-model-row">
            <span className="task-field-label">Model</span>
            <div className="task-model-value">
              <ModelSelector
                value={task.model}
                onChange={handleModelChange}
                effort={task.effort}
                onEffortChange={handleEffortChange}
                disabled={updatingField !== null || availableModels.length === 0}
                models={availableModels}
                favoriteModels={favoriteModels}
                defaultModel={defaultModel}
                defaultEffort={defaultEffort}
                onToggleFavorite={onToggleFavorite}
                onSetDefault={onSetDefault}
              />
              {modelIsLocal ? (
                <Badge tone="local" icon={<LockIcon />} title="Runs on a local model — prompts stay on your device">
                  Local
                </Badge>
              ) : (
                <Badge tone="accent" title={`Runs on ${modelProvider} (cloud)`}>Cloud</Badge>
              )}
              <span className="task-model-provider">{modelProvider}</span>
              {!modelIsKnown && (
                <Badge tone="danger" title="This model isn't in the current model list">Unavailable</Badge>
              )}
            </div>
          </div>
          {/* Both binary flags live together: whether the task runs, and
              whether its results are emailed. */}
          <div className="task-model-row task-toggle-row">
            <div className="task-toggle">
              <span className="task-field-label">Schedule</span>
              <div
                className="task-model-value task-switch-control"
                title={task.enabled ? 'This task runs on its schedule' : 'This task is paused and will not run on its schedule'}
              >
                <Switch
                  aria-label="Run this task on its schedule"
                  isSelected={task.enabled}
                  onChange={handleToggleEnabled}
                  isDisabled={isToggling}
                />
              </div>
            </div>
            <div className="task-toggle">
              <span className="task-field-label">Email</span>
              <div
                className="task-model-value task-switch-control"
                title={task.email ? 'Delivered results and failure alerts are emailed via Resend' : 'This task does not send email'}
              >
                <Switch
                  aria-label="Email task results"
                  isSelected={task.email === true}
                  onChange={handleEmailChange}
                  isDisabled={updatingField !== null}
                />
              </div>
            </div>
          </div>
          {configUpdateError && (
            <div className="task-config-update-error" role="alert">{configUpdateError}</div>
          )}
          {task.trigger && (
            <div className="task-condition">
              <span className="task-field-label">Deliver when</span>
              <p>{task.trigger.condition}</p>
            </div>
          )}
        </section>

        {/* 2 — Run history: an accordion of every run, latest result open by default */}
        <section className="task-history-section">
          <div className="section-header">
            <div className="section-header-group">
              <h3>Run history</h3>
              {history.length > 0 && <span className="history-count">{history.length}</span>}
            </div>
            <div className="section-header-group">
              {totalCost !== undefined && <span className="task-total-cost">Total: ${formatCost(totalCost)}</span>}
              {hasDelivered && (
                <Button variant="secondary" size="small" onPress={() => onAskAbout(task)}>Ask about this</Button>
              )}
              {/* In the page rather than the header: on the phone the header has
                  no room for it beside + and Settings. */}
              <Button variant="primary" size="small" onPress={handleRunNow} isDisabled={isChecking}>
                {isChecking ? 'Running…' : 'Run now'}
              </Button>
            </div>
          </div>
          {runError && <div className="task-run-error" role="alert">{runError}</div>}

          {history.length > 0 ? (
            <div className="task-history-list">
              {history.slice(0, 50).map((attempt, index) => {
                const key = `${tsKey(attempt.timestamp)}-${index}`;
                const deliveredContent = deliveredByTimestamp.get(tsKey(attempt.timestamp));
                const detail = attempt.error || attempt.reasoning;
                // The run's "output": the delivered result if it was delivered,
                // otherwise the skip/error reasoning.
                const output = (deliveredContent ?? detail ?? '').trim();
                const connectionRetries = attempt.usage?.connectionRetries ?? 0;
                const isExpanded = expandedKey === key;
                return (
                  <div key={key} className={`history-entry ${attempt.result} ${isExpanded ? 'expanded' : ''}`}>
                    {/* A full-width disclosure row, not a control the Button
                        primitive's sizes fit; React Aria's Button keeps the
                        press and focus behavior consistent. */}
                    <AriaButton
                      className="history-entry-header"
                      onPress={() => toggleRunExpanded(key)}
                      aria-expanded={isExpanded}
                    >
                      <svg
                        className={`disclosure-chevron sm ${isExpanded ? 'open' : ''}`}
                        width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.5"
                        aria-hidden="true"
                      >
                        <path d="M9 18l6-6-6-6" />
                      </svg>
                      <span className="history-time">{formatDate(attempt.timestamp)}</span>
                      <Badge tone={RESULT_TONE[attempt.result] ?? 'danger'}>{resultLabel(attempt.result)}</Badge>
                      <span className="history-summary">{oneLineSummary(output)}</span>
                    </AriaButton>
                    <div className="history-entry-expand">
                      <div className="history-entry-expand-inner">
                        {(attempt.runner || connectionRetries > 0) && (
                          <div className="history-run-metadata">
                            {attempt.runner && <span>Runner: {attempt.runner}</span>}
                            {connectionRetries > 0 && (
                              <span>Recovered after {connectionRetries} connection {connectionRetries === 1 ? 'retry' : 'retries'}</span>
                            )}
                          </div>
                        )}
                        {attempt.partialReasoning?.trim() && (
                          <ThinkingDisclosure
                            thinking={attempt.partialReasoning}
                            startedAt={0}
                            initialElapsedMs={0}
                            active={false}
                            label="Incomplete reasoning"
                          />
                        )}
                        <MarkdownContent content={output} className="history-delivered-content" />
                      </div>
                    </div>
                  </div>
                );
              })}
            </div>
          ) : (
            <div className="no-response">
              <p>No runs yet.</p>
              {task.enabled && (
                <p className="no-response-hint">
                  The task has not run yet — use “Run now” or wait for the next scheduled run.
                </p>
              )}
            </div>
          )}
        </section>

        {/* 3 — Prompt, at the very bottom. */}
        <section className="task-prompt-section">
          <div className="section-header">
            <h3>Prompt</h3>
          </div>
          <div className="task-instructions">
            <div>
              <p>{task.prompt}</p>
            </div>
          </div>
        </section>
      </div>

      {canAiEdit && (
        <AiEditPanel
          placeholder="Ask for a change to this task…"
          getCurrentContent={getTaskConfig}
          buildSystemPrompt={taskEditPrompt}
          applyNewContent={applyTaskEdit}
          resolveProposal={resolveTaskConfig}
          defaultModel={defaultModel!}
          availableModels={availableModels}
          favoriteModels={favoriteModels}
          onToggleFavorite={onToggleFavorite}
          onSetDefault={onSetDefault}
        />
      )}
    </div>
  );
}
