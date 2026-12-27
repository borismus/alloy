import { useContext, useMemo, useRef, useState } from 'react';
import {
  Autocomplete,
  AutocompleteStateContext,
  Button,
  DialogTrigger,
  Input,
  ListBox,
  ListBoxItem,
  Popover,
  SearchField,
  type Key,
} from 'react-aria-components';
import { ModelInfo } from '../types';
import { useIsMobile } from '../hooks/useIsMobile';
import { Badge, LockIcon, SegmentedControl } from './ui';
import { modelDisplayName, providerLabel, providerTag } from '../utils/models';
import { effectiveEffort, effortAfterSwitch, effortLabel, resolveModelChoice } from '../utils/effort';
import styles from './ModelSelector.module.css';

/**
 * Provenance chip: short provider tag ("OR", "MLX", "ANT"). Local (loopback/LAN)
 * models render a green padlock variant to signal prompts stay off the cloud;
 * the full provider name is in the tooltip.
 */
function ProviderTag({ model }: { model: ModelInfo }) {
  const tag = providerTag(model.provider, model.key);
  const full = providerLabel(model.provider, model.key);
  return (
    <span className={styles.providerTag}>
      {model.local ? (
        <Badge tone="local" icon={<LockIcon />} title={`${full} · runs locally, not sent to the cloud`}>
          {tag}
        </Badge>
      ) : (
        <Badge title={full}>{tag}</Badge>
      )}
    </span>
  );
}

/**
 * Effort at a glance: one bar per level the model has, filled up to the one
 * it will run at. All filled is the model's highest. Auto fills none and puts
 * a chip saying so over the bars, since an empty meter looks like the lowest.
 */
function EffortMeter({ model, effort }: { model: ModelInfo; effort?: string }) {
  const levels = model.efforts ?? [];
  const at = effort ? levels.indexOf(effort) : -1;
  return (
    <span
      className={styles.meter}
      title={effort ? `${effortLabel(effort)} effort` : 'Auto effort: the model decides'}
      data-effort={effort ?? 'auto'}
      aria-hidden="true"
    >
      <span className={styles.meterTrack}>
        {levels.map((level, i) => (
          <span key={level} className={`${styles.meterBar} ${i <= at ? styles.meterBarOn : ''}`} />
        ))}
      </span>
      {!effort && <span className={styles.meterAuto}>Auto</span>}
    </span>
  );
}

/**
 * The picker's last row: the chosen model's effort levels, or why it has none,
 * and whether the two together are the default for new chats and tasks.
 */
function EffortRow({ model, effort, savedDefault, onPick, onSetDefault }: {
  model: ModelInfo;
  effort?: string;
  /** Set when `model` is the default model, with the effort saved for it. */
  savedDefault?: { effort?: string };
  onPick: (effort: string | undefined) => void;
  /** Save the model at its chosen effort as the default. */
  onSetDefault?: () => void;
}) {
  const sectionRef = useRef<HTMLElement>(null);
  const levels = model.efforts ?? [];
  const auto = !model.defaultEffort;
  const savedAt = savedDefault && effectiveEffort(model, savedDefault.effort);
  const hasOwnDefault = !!savedDefault?.effort && savedAt === savedDefault.effort;
  const isDefault = !!savedDefault && savedAt === effort;
  // The dot is on the level new chats start at when this is the default model,
  // else on the level the model's provider names.
  const marked = savedDefault ? savedAt ?? AUTO : model.defaultEffort;
  const options = [
    ...(auto && levels.length ? [{ id: AUTO, label: 'Auto', marked: marked === AUTO }] : []),
    ...levels.map(level => ({ id: level, label: effortLabel(level), marked: level === marked })),
  ];
  const note = !levels.length
    ? (model.local ? `${model.name} runs on your Mac and has no effort setting.` : `${model.name} has no effort setting.`)
    : hasOwnDefault
      ? `The dot marks your default, ${effortLabel(savedAt!)}.`
      : auto
        ? 'With Auto, the model decides.'
        : `The dot marks its default, ${effortLabel(model.defaultEffort!)}.`;
  const at = levels.length ? ` at ${effort ? effortLabel(effort) : 'Auto'}` : '';
  return (
    <section ref={sectionRef} tabIndex={-1} className={styles.effort} aria-label="Effort">
      <div className={styles.effortHead}>
        <span className={styles.effortTitle}>Effort</span>
        <span className={styles.effortModel}>{model.name}</span>
      </div>
      {levels.length > 0 && (
        <SegmentedControl
          aria-label={`Effort for ${model.name}`}
          options={options}
          value={effort ?? AUTO}
          onChange={id => onPick(id === AUTO ? undefined : id)}
        />
      )}
      <div className={styles.effortFoot}>
        <p className={styles.effortNote}>{note}</p>
        {onSetDefault && (
          <>
            <span role="status" className={styles.isDefault}>
              {isDefault && <><DefaultIcon />Default</>}
            </span>
            {!isDefault && (
              <Button
                className={styles.effortSetDefault}
                aria-label={`Set ${model.name}${at} as default`}
                onPress={() => {
                  // The button goes away once this is the default. Keep focus
                  // in the picker, so Escape still closes it.
                  sectionRef.current?.focus();
                  onSetDefault();
                }}
              >
                Set default
              </Button>
            )}
          </>
        )}
      </div>
    </section>
  );
}

const AUTO = 'auto';

function searchText(text: string): string {
  return text.toLowerCase().replace(/[-_\s]+/g, ' ');
}

/**
 * Pre-sorting key: 0 = exact, 1 = name prefix, 2 = name substring,
 * 3 = provider name/tag, 4 = key substring, 5 = no match. Lower wins.
 */
function rankMatch(query: string, model: ModelInfo): number {
  const q = searchText(query);
  const name = searchText(model.name);
  const key = searchText(model.key);
  const provider = searchText(providerLabel(model.provider, model.key));
  const tag = searchText(providerTag(model.provider, model.key));
  if (name === q || key === q || provider === q || tag === q) return 0;
  if (name.startsWith(q)) return 1;
  if (name.includes(q)) return 2;
  if (provider.includes(q) || tag.includes(q)) return 3;
  if (key.includes(q)) return 4;
  return 5;
}

interface ModelSelectorProps {
  value: string;  // Format: "provider/model-id"
  onChange: (modelKey: string) => void;
  disabled: boolean;
  models: ModelInfo[];
  favoriteModels?: string[];  // Format: "provider/model-id"
  /** The one configured model used for new resources. */
  defaultModel?: string;
  /** The effort saved with `defaultModel`; unset is that model's own default. */
  defaultEffort?: string;
  /** Toggle a non-default model's favorite state. */
  onToggleFavorite?: (modelKey: string) => void;
  /**
   * Assign a model as the default, at `effort` or at its own default, without
   * changing its favorite state.
   */
  onSetDefault?: (modelKey: string, effort?: string) => void;
  /** The chosen effort level; unset is the model's default (or Auto). */
  effort?: string;
  /**
   * Choose an effort for `modelKey` (`undefined` for Auto). Without it the
   * picker shows no effort at all, as where a model edits a note.
   */
  onEffortChange?: (effort: string | undefined, modelKey: string) => void;
}

export function ModelSelector({
  value,
  onChange,
  disabled,
  models,
  favoriteModels = [],
  defaultModel,
  defaultEffort,
  onToggleFavorite,
  onSetDefault,
  effort,
  onEffortChange,
}: ModelSelectorProps) {
  const [isOpen, setIsOpen] = useState(false);
  // Focusing the search field on open pops the iOS software keyboard, which
  // resizes the visual viewport and moves the composer several hundred px — the
  // popover is positioned against the pre-keyboard layout and ends up stranded
  // underneath the keyboard, showing only the search box. Mobile users pick from
  // favorites far more often than they type, so leave focus to an explicit tap.
  const isMobile = useIsMobile();

  // A key saved before Antigravity's efforts were folded names a variant.
  const choice = resolveModelChoice(value, models);
  const selectedModel = models.find(m => m.key === choice.key);
  const selectedLabel = selectedModel?.name
    || (value ? modelDisplayName(value, models) : '')
    || 'Select Model';
  const showsEffort = !!onEffortChange && !!selectedModel?.efforts?.length;
  const runsAt = effectiveEffort(selectedModel, effort ?? choice.effort);
  const effortText = showsEffort ? `, ${runsAt ? effortLabel(runsAt) : 'Auto'} effort` : '';

  // The effort chosen here goes with the chosen model only; any other model
  // becomes the default at its own.
  const chosenEffort = onEffortChange ? effortAfterSwitch(effort ?? choice.effort, selectedModel) : undefined;
  const setDefault = onSetDefault && ((key: string) =>
    onSetDefault(key, key === choice.key ? chosenEffort : undefined));
  const savedChoice = defaultModel ? resolveModelChoice(defaultModel, models) : undefined;
  const savedModel = models.find(m => m.key === savedChoice?.key);
  const savedEffort = defaultEffort ?? savedChoice?.effort;
  const savedAt = effectiveEffort(savedModel, savedEffort);
  const defaultHint = onEffortChange && savedModel?.efforts?.length
    ? (savedAt ? effortLabel(savedAt) : 'Auto')
    : undefined;

  // Use onAction (fires on every row activation) rather than onSelectionChange
  // so clicking the already-selected model still closes the picker.
  const handlePick = (key: Key) => {
    onChange(String(key));
    setIsOpen(false);
  };

  return (
    <DialogTrigger isOpen={isOpen} onOpenChange={(open) => !disabled && setIsOpen(open)}>
      <Button className={styles.trigger} isDisabled={disabled} aria-label={`Model: ${selectedLabel}${effortText}`}>
        {selectedModel && <ProviderTag model={selectedModel} />}
        <span className={styles.triggerLabel}>{selectedLabel}</span>
        {showsEffort && selectedModel && <EffortMeter model={selectedModel} effort={runsAt} />}
        <svg className={styles.chevron} viewBox="0 0 12 12" aria-hidden="true">
          <path d="M2.5 4.5 6 8l3.5-3.5" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" />
        </svg>
      </Button>
      <Popover className={styles.popover} placement="top end">
        {/* Autocomplete provides the search-to-list keyboard bridge; filtering
            and ranking are done in ModelResults so the list can show favorites
            only when empty, so disable Autocomplete's own filter. */}
        <Autocomplete filter={() => true}>
          <SearchField className={styles.search} aria-label="Search models" autoFocus={!isMobile}>
            <Input className={styles.searchInput} placeholder="Search models…" autoCorrect="off" autoCapitalize="off" spellCheck={false} />
          </SearchField>
          <ModelResults
            value={choice.key}
            models={models}
            favoriteModels={favoriteModels}
            defaultModel={defaultModel}
            onPick={handlePick}
            onToggleFavorite={onToggleFavorite}
            onSetDefault={setDefault}
            defaultHint={defaultHint}
            effortHint={showsEffort ? (runsAt ? effortLabel(runsAt) : 'Auto') : undefined}
          />
        </Autocomplete>
        {onEffortChange && selectedModel && (
          <EffortRow
            model={selectedModel}
            effort={runsAt}
            savedDefault={selectedModel.key === savedModel?.key ? { effort: savedEffort } : undefined}
            // Stays open, so the level can be made the default next.
            onPick={next => onEffortChange(next, selectedModel.key)}
            onSetDefault={setDefault && (() => setDefault(selectedModel.key))}
          />
        )}
      </Popover>
    </DialogTrigger>
  );
}

interface ModelResultsProps {
  value: string;
  models: ModelInfo[];
  favoriteModels: string[];
  defaultModel?: string;
  onPick: (key: Key) => void;
  onToggleFavorite?: (modelKey: string) => void;
  onSetDefault?: (modelKey: string) => void;
  /** The chosen model's effort, shown at the end of its row. */
  effortHint?: string;
  /** The default model's saved effort, shown on its row. */
  defaultHint?: string;
}

type ModelPreference = 'none' | 'favorite' | 'default';

interface FavoriteControlProps {
  model: ModelInfo;
  isFavorite: boolean;
  onToggle?: (modelKey: string) => void;
}

/** A plain two-state favorite toggle. Defaults use a separate, static marker. */
function FavoriteControl({ model, isFavorite, onToggle }: FavoriteControlProps) {
  const label = isFavorite
    ? `Remove ${model.name} from favorites`
    : `Add ${model.name} to favorites`;

  return (
    <span
      role="button"
      tabIndex={0}
      className={`${styles.star} ${isFavorite ? styles.starOn : ''}`}
      aria-label={label}
      title={label}
      data-favorite={isFavorite}
      onPointerDown={(event) => { event.preventDefault(); event.stopPropagation(); }}
      onClick={(event) => {
        event.stopPropagation();
        onToggle?.(model.key);
      }}
      onKeyDown={(event) => {
        if (event.key !== 'Enter' && event.key !== ' ') return;
        event.preventDefault();
        event.stopPropagation();
        onToggle?.(model.key);
      }}
    >
      {isFavorite ? '★' : '☆'}
    </span>
  );
}

function DefaultIcon() {
  return (
    <svg viewBox="0 0 20 20" aria-hidden="true">
      <circle cx="10" cy="10" r="7.25" />
      <path d="m6.75 10.1 2.05 2.05 4.45-4.55" />
    </svg>
  );
}

function DefaultMarker({ effort }: { effort?: string }) {
  const label = effort ? `Default model, ${effort} effort` : 'Default model';
  return (
    <span
      className={styles.defaultMarker}
      role="img"
      aria-label={label}
      title={label}
    >
      <DefaultIcon />
    </span>
  );
}

function SetDefaultControl({ model, onSetDefault }: {
  model: ModelInfo;
  onSetDefault?: (modelKey: string) => void;
}) {
  const label = `Set ${model.name} as default`;
  return (
    <span
      role="button"
      tabIndex={0}
      className={styles.setDefault}
      aria-label={label}
      title={label}
      onPointerDown={(event) => { event.preventDefault(); event.stopPropagation(); }}
      onClick={(event) => {
        event.stopPropagation();
        onSetDefault?.(model.key);
      }}
      onKeyDown={(event) => {
        if (event.key !== 'Enter' && event.key !== ' ') return;
        event.preventDefault();
        event.stopPropagation();
        onSetDefault?.(model.key);
      }}
    >
      Set default
    </span>
  );
}

// Reads the live query from the Autocomplete so the list can show favorites
// only when empty and relevance-ranked matches while searching.
function ModelResults({
  value,
  models,
  favoriteModels,
  defaultModel,
  onPick,
  onToggleFavorite,
  onSetDefault,
  effortHint,
  defaultHint,
}: ModelResultsProps) {
  const state = useContext(AutocompleteStateContext);
  const query = (state?.inputValue ?? '').trim();
  // Favorites and the default may be saved as an Antigravity variant; they
  // pin its family. Unstarring removes every saved key behind the family.
  const savedKeys = useMemo(() => {
    const byKey = new Map<string, string[]>();
    for (const saved of favoriteModels) {
      const key = resolveModelChoice(saved, models).key;
      byKey.set(key, [...(byKey.get(key) ?? []), saved]);
    }
    return byKey;
  }, [favoriteModels, models]);
  const resolvedDefault = defaultModel ? resolveModelChoice(defaultModel, models).key : undefined;
  const preferenceFor = (key: string): ModelPreference =>
    key === resolvedDefault ? 'default' : savedKeys.has(key) ? 'favorite' : 'none';
  const toggleFavorite = onToggleFavorite && ((key: string) => {
    const saved = savedKeys.get(key);
    if (saved) saved.forEach(onToggleFavorite);
    else onToggleFavorite(key);
  });
  const hintFor = (model: { key: string }) =>
    model.key === value ? effortHint : model.key === resolvedDefault ? defaultHint : undefined;
  const hasPinnedModels = models.some(model => preferenceFor(model.key) !== 'none');

  // Rows shown while this popover has been open. Toggling a favorite must
  // restyle the row, not yank it out from under the pointer — so the empty-query
  // list can grow but never shrinks until the next open.
  const [sessionPinnedKeys] = useState(() => new Set<string>());

  const rows = useMemo<Array<ModelInfo & { preference: ModelPreference }>>(() => {
    let list: ModelInfo[];
    if (query.length === 0) {
      for (const model of models) {
        if (preferenceFor(model.key) !== 'none') sessionPinnedKeys.add(model.key);
      }
      // With no configured default or favorites, pin the selected model so the
      // picker has a useful starting row.
      if (sessionPinnedKeys.size === 0) {
        const selected = models.find(model => model.key === value);
        if (selected) sessionPinnedKeys.add(selected.key);
      }
      list = models.filter(model => sessionPinnedKeys.has(model.key));
    } else {
      list = models
        .map(m => ({ m, rank: rankMatch(query, m) }))
        .filter(x => x.rank < 5)
        .sort((a, b) => a.rank - b.rank || a.m.name.localeCompare(b.m.name))
        .map(x => x.m);
    }

    // The default is a separate, fixed choice above the mutable favorites.
    // Stable sort preserves relevance/catalog order for every other row.
    list.sort((a, b) => Number(b.key === resolvedDefault) - Number(a.key === resolvedDefault));

    // Bake preference into each row so React Aria refreshes the star's color and
    // accessible label after an optimistic config update.
    return list.map(model => ({ ...model, preference: preferenceFor(model.key) }));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [query, value, models, savedKeys, resolvedDefault]);

  return (
    <ListBox
      className={styles.list}
      aria-label="Models"
      items={rows}
      // Rows are cached per item; these change while the picker is open.
      dependencies={[effortHint, defaultHint, onSetDefault]}
      onAction={onPick}
      renderEmptyState={() => (
        <div className={styles.empty}>
          {models.length === 0
            ? 'Loading models…'
            : query.length === 0
              ? (hasPinnedModels ? 'No pinned models match.' : 'No favorites yet — search for a model, then select ☆.')
              : 'No models match your search.'}
        </div>
      )}
    >
      {(model) => (
        <ListBoxItem
          id={model.key}
          textValue={model.name}
          data-default={model.preference === 'default' || undefined}
          className={`${styles.option} ${model.key === value ? styles.optionCurrent : ''} ${model.preference === 'default' ? styles.optionDefault : ''}`}
        >
          {model.preference === 'default' ? (
            <DefaultMarker effort={defaultHint} />
          ) : (
            <FavoriteControl
              model={model}
              isFavorite={model.preference === 'favorite'}
              onToggle={toggleFavorite}
            />
          )}
          <ProviderTag model={model} />
          <span className={styles.optionName}>{model.name}</span>
          {hintFor(model) && <span className={styles.optionEffort}>{hintFor(model)}</span>}
          {model.preference !== 'default' && onSetDefault && (
            <SetDefaultControl model={model} onSetDefault={onSetDefault} />
          )}
        </ListBoxItem>
      )}
    </ListBox>
  );
}
