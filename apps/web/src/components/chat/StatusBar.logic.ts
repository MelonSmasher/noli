import {
  anyAccountDriverOf,
  AUTO_EFFORT_CHOICE_ID,
  type EnvironmentId,
  type ModelSelection,
  type OrchestrationV2Run,
  type ProviderOptionDescriptor,
  type ProviderOptionSelection,
} from "@noli/contracts";
import { toServerClock } from "@noli/client-runtime/clock";
import type { ContextWindowSnapshot } from "@noli/client-runtime/state/context-window";
import { getDescriptorStringValue, isReasoningSelect } from "@noli/client-runtime/model-traits";
import {
  getProviderOptionCurrentLabel,
  getProviderOptionDescriptors,
  resolveSelectableModel,
} from "@noli/shared/model";

import { type ProviderInstanceEntry, shouldShowInstanceBadge } from "../../providerInstances";
import { getProviderModelCapabilities } from "../../providerModels";
import { getTriggerDisplayModelName } from "./providerIconUtils";

export type StatusBarActivity = "working" | "waiting" | "idle";

export interface StatusBarInput {
  readonly isWorking: boolean;
  /** An approval or question waits on the user. */
  readonly needsUser: boolean;
  /** Background work the agent started is still pending after its turn. */
  readonly backgroundPending: boolean;
  readonly workStartedAt: string | null;
  /** The run in progress, or the latest one while idle. */
  readonly run: Pick<
    OrchestrationV2Run,
    "providerInstanceId" | "modelSelection" | "autoEffort" | "prewalk" | "fallback"
  > | null;
  readonly entries: ReadonlyArray<ProviderInstanceEntry>;
  readonly contextWindow: StatusBarContextInput | null;
}

type StatusBarContextInput = Pick<
  ContextWindowSnapshot,
  "usedTokens" | "maxTokens" | "usedPercentage" | "autoCompactThreshold"
>;

export interface StatusBarModel {
  readonly activity: StatusBarActivity;
  readonly workStartedAt: string | null;
  readonly model: {
    readonly label: string;
    readonly entry: ProviderInstanceEntry | null;
    /** Another account of the same provider exists, so the bar names this one. */
    readonly showAccount: boolean;
    readonly prewalk: "plan" | "implement" | null;
    readonly fallback: boolean;
  } | null;
  readonly effort: {
    readonly descriptor: Extract<ProviderOptionDescriptor, { type: "select" }>;
    readonly current: string;
    readonly label: string;
    /** Auto chose this level for the run. */
    readonly auto: boolean;
  } | null;
  readonly context: {
    readonly usedTokens: number;
    readonly maxTokens: number | null;
    readonly percent: number | null;
    readonly thresholdPercent: number | null;
    readonly tone: "warning" | "error" | null;
  } | null;
}

function resolveActivity(input: StatusBarInput): StatusBarActivity {
  if (input.needsUser) return "waiting";
  if (input.isWorking) return "working";
  return input.backgroundPending ? "waiting" : "idle";
}

const isAnyAccount = (entry: ProviderInstanceEntry) =>
  anyAccountDriverOf(entry.instanceId) === entry.driverKind;

/** The other reasons mean the model's default stood in, not a level Auto chose. */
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

function resolveContext(snapshot: StatusBarContextInput | null): StatusBarModel["context"] {
  if (snapshot === null) return null;
  const maxTokens =
    snapshot.maxTokens != null && snapshot.maxTokens > 0 ? snapshot.maxTokens : null;
  const percent =
    maxTokens !== null && snapshot.usedPercentage !== null
      ? Math.round(Math.max(0, Math.min(100, snapshot.usedPercentage)))
      : null;
  const threshold = snapshot.autoCompactThreshold ?? null;
  const thresholdPercent =
    maxTokens !== null && threshold !== null && threshold > 0 && threshold < maxTokens
      ? (threshold / maxTokens) * 100
      : null;
  return {
    usedTokens: snapshot.usedTokens,
    maxTokens,
    percent,
    thresholdPercent,
    tone: percent === null ? null : percent >= 90 ? "error" : percent >= 80 ? "warning" : null,
  };
}

/** What the thread's status bar shows: activity, the model and effort at work, and context use. */
export function deriveStatusBarModel(input: StatusBarInput): StatusBarModel {
  const activity = resolveActivity(input);
  // Before the first run the composer shows the pick; the bar names only what ran.
  const selection = input.run?.modelSelection ?? null;
  // "Any account" selections name no instance; the run records the account it routed to.
  const instanceId = input.run?.providerInstanceId;
  const entry = input.entries.find((candidate) => candidate.instanceId === instanceId) ?? null;

  let model: StatusBarModel["model"] = null;
  let effort: StatusBarModel["effort"] = null;
  if (selection) {
    const slug = entry
      ? resolveSelectableModel(entry.driverKind, selection.model, entry.models)
      : null;
    const known = entry?.models.find((candidate) => candidate.slug === slug);
    model = {
      label: known ? getTriggerDisplayModelName(known, entry?.driverKind) : selection.model,
      entry,
      // The "any account" router is not an account, so it does not count. A run never carries
      // its id: the run records the account it routed to.
      showAccount:
        entry !== null &&
        shouldShowInstanceBadge(
          entry,
          input.entries.filter((candidate) => !isAnyAccount(candidate)),
        ),
      // A plan run whose implementation never ran stays the latest run; idle, it plans nothing.
      prewalk: activity === "idle" ? null : (input.run?.prewalk?.phase ?? null),
      fallback: input.run?.fallback !== undefined,
    };
    if (entry) {
      const autoEffort = input.run?.autoEffort;
      const options = effectiveOptions(selection, autoEffort);
      const descriptor =
        getProviderOptionDescriptors({
          caps: getProviderModelCapabilities(entry.models, selection.model, entry.driverKind),
          selections: options,
        }).find(isReasoningSelect) ?? null;
      // The picker turns a prompt-injected level such as Ultrathink into the default; the run sent it.
      const stated = options?.find((option) => option.id === descriptor?.id)?.value;
      const injected =
        typeof stated === "string" && descriptor?.promptInjectedValues?.includes(stated)
          ? stated
          : null;
      const current = injected ?? getDescriptorStringValue(descriptor);
      if (descriptor && current !== null) {
        effort = {
          // Auto is not a step on the scale; leaving it in would shift every level's fill.
          descriptor: {
            ...descriptor,
            options: descriptor.options.filter((option) => option.id !== AUTO_EFFORT_CHOICE_ID),
          },
          current,
          label:
            (injected === null
              ? getProviderOptionCurrentLabel(descriptor)
              : descriptor.options.find((option) => option.id === injected)?.label) ?? current,
          auto:
            autoEffort?.level !== undefined &&
            AUTO_CHOSE.has(autoEffort.reason) &&
            current !== AUTO_EFFORT_CHOICE_ID,
        };
      }
    }
  }

  return {
    activity,
    workStartedAt: activity === "idle" ? null : input.workStartedAt,
    model,
    effort,
    context: resolveContext(input.contextWindow),
  };
}

/** The turn's age as a clock, `m:ss` or `h:mm:ss`, measured on the thread's server clock. */
export function formatStatusBarClock(
  startIso: string,
  environmentId: EnvironmentId,
  nowMs: number,
): string {
  const startedAtMs = Date.parse(startIso);
  const total = Number.isFinite(startedAtMs)
    ? Math.max(0, Math.floor((toServerClock(environmentId, nowMs) - startedAtMs) / 1000))
    : 0;
  const pad = (value: number) => String(value).padStart(2, "0");
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor(total / 60) % 60;
  return hours > 0
    ? `${hours}:${pad(minutes)}:${pad(total % 60)}`
    : `${minutes}:${pad(total % 60)}`;
}
