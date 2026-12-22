import {
  AUTO_EFFORT_CHOICE_ID,
  type ModelSelection,
  type OrchestrationV2Run,
  type ProviderOptionDescriptor,
  type ProviderOptionSelection,
  type RunId,
} from "@noli/contracts";
import { getDescriptorStringValue, isReasoningSelect } from "@noli/client-runtime/model-traits";
import { REASONING_EFFORT_OPTION_IDS } from "@noli/client-runtime/state/thread-execution";
import {
  DEFAULT_VARIANT_CHOICE_ID,
  getProviderOptionCurrentLabel,
  getProviderOptionDescriptors,
  resolveSelectableModel,
} from "@noli/shared/model";

import {
  EFFORT_SPARKLE_MIN_RANK,
  type EffortRank,
  effortRankForLevels,
  effortRankForName,
} from "@noli/shared/brand/effort";
import type { ProviderInstanceEntry } from "../../providerInstances";
import { getProviderModelCapabilities } from "../../providerModels";

type SelectDescriptor = Extract<ProviderOptionDescriptor, { type: "select" }>;

// Older servers offer Ultracode as a level. It changes the workflow, so it keeps its name.
// Max, OpenAI's Persistent (its Max) and Ultra sit above the glyph's scale. Default and Auto leave
// the level to the agent and the judge, as OpenCode's default variant does; none is a step.
const NAMED_LEVELS = new Set([
  "ultracode",
  "max",
  "persistent",
  "default",
  "ultra",
  AUTO_EFFORT_CHOICE_ID,
  DEFAULT_VARIANT_CHOICE_ID,
]);
const OFF_LEVELS = new Set(["off", "none"]);
// Longer scales show the level's name instead.
const MAX_BARS = 7;

/**
 * Maps a reasoning select to a scale: one step per ordinary level, filled up to the current one,
 * with an off level as none filled. Max, Default, Ultra, prompt-injected and workflow levels keep
 * their names. The brain's rank comes from the level's name, so every surface and machine draws a
 * level alike; a scale with names off the table (an ACP agent's own) spreads by position.
 */
export function resolveEffortGlyph(descriptor: SelectDescriptor, current: string | null) {
  const special = new Set([...(descriptor.promptInjectedValues ?? []), ...NAMED_LEVELS]);
  const listed = descriptor.options.filter((option) => !special.has(option.id));
  if (listed.length < 2 || listed.length > MAX_BARS || current === null) return null;
  // ACP agents may list levels high to low; an off level last marks that order.
  const levels = OFF_LEVELS.has(listed.at(-1)!.id) ? listed.toReversed() : listed;
  const startsAtOff = OFF_LEVELS.has(levels[0]!.id);
  const count = startsAtOff ? levels.length - 1 : levels.length;
  if (special.has(current)) {
    const label = descriptor.options.find((option) => option.id === current)?.label ?? current;
    return { count, filled: count, rank: effortRankForName(current) ?? 0, special: label, label };
  }
  const index = levels.findIndex((option) => option.id === current);
  if (index < 0) return null;
  const filled = startsAtOff ? index : index + 1;
  const named = levels.every((option) => effortRankForName(option.id) !== undefined);
  return {
    count,
    filled,
    rank: (named ? effortRankForName(current) : undefined) ?? effortRankForLevels(count, filled),
    special: null,
    label: levels[index]!.label,
  };
}

export type EffortRun = Pick<OrchestrationV2Run, "providerInstanceId" | "modelSelection"> &
  Partial<Pick<OrchestrationV2Run, "autoEffort">>;

export interface RunEffort {
  readonly descriptor: Extract<ProviderOptionDescriptor, { type: "select" }>;
  readonly current: string;
  readonly label: string;
  /** Auto chose this level for the run. */
  readonly auto: boolean;
}

/** With any other reason, Auto chose the level only if the run `kept` the thread's last one. */
const AUTO_CHOSE = new Set(["judged", "capped", "auto_model_first_turn"]);

/** Auto effort is sent as the level the judge chose; show that level, not "auto". */
function effectiveOptions(
  selection: ModelSelection,
  autoEffort: OrchestrationV2Run["autoEffort"],
): ReadonlyArray<ProviderOptionSelection> | undefined {
  const level = autoEffort?.level;
  if (autoEffort === undefined || level === undefined) return selection.options;
  const options = selection.options ?? [];
  const replaced = options.some((option) => option.id === autoEffort.optionId);
  return replaced
    ? options.map((option) =>
        option.id === autoEffort.optionId ? { id: option.id, value: level } : option,
      )
    : [...options, { id: autoEffort.optionId, value: level }];
}

/** The reasoning level a run used, read against its account's model. */
export function resolveRunEffort(run: EffortRun, entry: ProviderInstanceEntry): RunEffort | null {
  const selection = run.modelSelection;
  const options = effectiveOptions(selection, run.autoEffort);
  const descriptor =
    getProviderOptionDescriptors({
      caps: getProviderModelCapabilities(entry.models, selection.model, entry.driverKind),
      selections: options,
    }).find(isReasoningSelect) ?? null;
  if (descriptor === null) return null;
  // The picker turns a prompt-injected level such as Ultrathink into the default; the run sent it.
  const stated = options?.find((option) => option.id === descriptor.id)?.value;
  const injected =
    typeof stated === "string" && descriptor.promptInjectedValues?.includes(stated) ? stated : null;
  const current = injected ?? getDescriptorStringValue(descriptor);
  if (current === null) return null;
  return {
    descriptor,
    current,
    label:
      (injected === null
        ? getProviderOptionCurrentLabel(descriptor)
        : descriptor.options.find((option) => option.id === injected)?.label) ?? current,
    auto:
      run.autoEffort?.level !== undefined &&
      (run.autoEffort.kept === true || AUTO_CHOSE.has(run.autoEffort.reason)) &&
      current !== AUTO_EFFORT_CHOICE_ID,
  };
}

/** How full the brain draws for a run's level; Default and unreadable levels leave it empty. */
export function runEffortRank(effort: RunEffort | null): EffortRank {
  if (effort === null) return 0;
  // A scale too short or long for the glyph still has its level's name.
  return (
    resolveEffortGlyph(effort.descriptor, effort.current)?.rank ??
    effortRankForName(effort.current) ??
    0
  );
}

// Pi states its effort as `thinking`; Claude's boolean `thinking` is skipped as a non-string.
const EFFORT_OPTION_IDS = new Set([...REASONING_EFFORT_OPTION_IDS, "thinking"]);

/** Without the run's account or model (a linked environment's thread), read the level by name. */
function rankByName(run: EffortRun): EffortRank {
  const level =
    run.autoEffort?.level ??
    run.modelSelection.options?.find(
      (option) => typeof option.value === "string" && EFFORT_OPTION_IDS.has(option.id),
    )?.value;
  return typeof level === "string" ? (effortRankForName(level) ?? 0) : 0;
}

type RankedRun = EffortRun & Pick<OrchestrationV2Run, "id">;

/**
 * What the timeline's brains read: each run's rank, the run the Thinking row stands for, and the
 * run that is thinking now, whose brains move.
 */
export interface TimelineEffort {
  readonly ranks: ReadonlyMap<RunId, EffortRank>;
  readonly activeRunId: RunId | null;
  readonly liveRunId: RunId | null;
}

function sameRanks(a: ReadonlyMap<RunId, EffortRank>, b: ReadonlyMap<RunId, EffortRank>) {
  if (a.size !== b.size) return false;
  for (const [runId, rank] of a) if (b.get(runId) !== rank) return false;
  return true;
}

function sameEntries(
  a: ReadonlyArray<ProviderInstanceEntry>,
  b: ReadonlyArray<ProviderInstanceEntry>,
) {
  return (
    a.length === b.length &&
    a.every(
      (entry, index) =>
        entry.instanceId === b[index]!.instanceId &&
        entry.driverKind === b[index]!.driverKind &&
        entry.models === b[index]!.models,
    )
  );
}

function runEffortKey(run: RankedRun): string {
  return JSON.stringify([
    run.id,
    run.providerInstanceId,
    run.modelSelection.model,
    run.modelSelection.options ?? [],
    run.autoEffort?.optionId ?? null,
    run.autoEffort?.level ?? null,
  ]);
}

function rankRun(run: RankedRun, entries: ReadonlyArray<ProviderInstanceEntry>): EffortRank {
  const entry = entries.find((candidate) => candidate.instanceId === run.providerInstanceId);
  const rank = entry ? runEffortRank(resolveRunEffort(run, entry)) : 0;
  // A model gone from the account's catalog still has its level's name.
  const known =
    entry !== undefined &&
    resolveSelectableModel(entry.driverKind, run.modelSelection.model, entry.models) !== null;
  return rank === 0 && !known ? rankByName(run) : rank;
}

/**
 * The timeline's effort state. Runs are republished on every stream event; a run object seen
 * before reuses its cached key, so an event costs one pointer check per run. Only a run whose key
 * changed is resolved again, and the state keeps its identity until a rank or the active run
 * changes. Entries compare by content, since a parent render may rebuild the same list.
 */
export function createTimelineEffortProjector() {
  const keys = new WeakMap<RankedRun, string>();
  const previousKeys: string[] = [];
  let rankByKey = new Map<string, EffortRank>();
  let sourceRuns: ReadonlyArray<RankedRun> | null = null;
  let sourceEntries: ReadonlyArray<ProviderInstanceEntry> | null = null;
  let value: TimelineEffort = { ranks: new Map(), activeRunId: null, liveRunId: null };
  return (
    runs: ReadonlyArray<RankedRun>,
    entries: ReadonlyArray<ProviderInstanceEntry>,
    activeRunId: RunId | null,
    liveRunId: RunId | null,
  ): TimelineEffort => {
    let ranks = value.ranks;
    if (runs !== sourceRuns || entries !== sourceEntries) {
      const entriesChanged = sourceEntries === null || !sameEntries(entries, sourceEntries);
      if (entriesChanged) rankByKey = new Map();
      let changed = entriesChanged || runs.length !== previousKeys.length;
      for (const [index, run] of runs.entries()) {
        let key = keys.get(run);
        if (key === undefined) {
          key = runEffortKey(run);
          keys.set(run, key);
        }
        if (previousKeys[index] !== key) {
          previousKeys[index] = key;
          changed = true;
        }
      }
      previousKeys.length = runs.length;
      if (changed) {
        const nextByKey = new Map<string, EffortRank>();
        const next = new Map<RunId, EffortRank>();
        for (const [index, run] of runs.entries()) {
          const key = previousKeys[index]!;
          const rank = rankByKey.get(key) ?? rankRun(run, entries);
          nextByKey.set(key, rank);
          if (rank > 0) next.set(run.id, rank);
        }
        rankByKey = nextByKey;
        if (!sameRanks(next, ranks)) ranks = next;
      }
      sourceRuns = runs;
      sourceEntries = entries;
    }
    if (
      ranks !== value.ranks ||
      activeRunId !== value.activeRunId ||
      liveRunId !== value.liveRunId
    ) {
      value = { ranks, activeRunId, liveRunId };
    }
    return value;
  };
}

/** A brain's state as one number, rank plus `LIVE`, so a brain re-renders only when it changes. */
const LIVE = 8;

export interface TimelineEffortStore {
  readonly subscribe: (listener: () => void) => () => void;
  readonly brain: (runId: RunId | null | undefined) => number;
  readonly activeRunId: () => RunId | null;
}

export function brainRank(state: number): EffortRank {
  return (state % LIVE) as EffortRank;
}

export function brainLive(state: number): boolean {
  return state >= LIVE;
}

const EMPTY_EFFORT: TimelineEffort = { ranks: new Map(), activeRunId: null, liveRunId: null };

/**
 * The timeline's effort state behind a store. `update` runs in render; `publish` runs after commit
 * and wakes only the brains whose rank or live state changed, not every brain in history.
 */
export function createTimelineEffortStore() {
  const project = createTimelineEffortProjector();
  const listeners = new Set<() => void>();
  let current = EMPTY_EFFORT;
  let published = current;
  const store: TimelineEffortStore = {
    subscribe: (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    brain: (runId) => {
      if (!runId) return 0;
      const rank = current.ranks.get(runId) ?? 0;
      // Only sparkles move, so a lower brain ignores which run is live.
      return rank >= EFFORT_SPARKLE_MIN_RANK && runId === current.liveRunId ? rank + LIVE : rank;
    },
    activeRunId: () => current.activeRunId,
  };
  return {
    store,
    update: (...args: Parameters<typeof project>) => {
      current = project(...args);
    },
    publish: () => {
      if (published === current) return;
      published = current;
      for (const listener of listeners) listener();
    },
  };
}

export const EMPTY_EFFORT_STORE: TimelineEffortStore = {
  subscribe: () => () => {},
  brain: () => 0,
  activeRunId: () => null,
};
