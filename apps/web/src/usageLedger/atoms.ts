import type { LedgerAnswer } from "@noli/client-runtime/state/fleet-ledger";
import { threadKey } from "@noli/client-runtime/state/entities";
import { createEnvironmentRpcQueryAtomFamily } from "@noli/client-runtime/state/runtime";
import { sessionDeniesScope } from "@noli/client-runtime/state/session";
import {
  AuthOrchestrationReadScope,
  type EnvironmentId,
  type FleetUsageBucket,
  type FleetUsageGroupBy,
  type FleetUsagePeriod,
  type ProjectId,
  type ScopedThreadRef,
  type ThreadId,
  WS_METHODS,
} from "@noli/contracts";
import { AsyncResult, Atom } from "effect/reactivity";

import { connectionAtomRuntime } from "../connection/runtime";
import { orchestrationEnvironment } from "../state/orchestration";
import { environmentSummaries } from "../state/presentation";
import { serverEnvironment } from "../state/server";
import { environmentSession, sessionHasScope } from "../state/session";
import { environmentThreadShells } from "../state/threads";

/** One machine's ledger read; asked again only when the period or grouping changes or goes stale. */
const ledgerUsageOverview = createEnvironmentRpcQueryAtomFamily(connectionAtomRuntime, {
  label: "environment-data:usage-ledger:overview",
  tag: WS_METHODS.usageLedgerOverview,
  staleTimeMs: 60_000,
  idleTtlMs: 5 * 60_000,
});

/** Kept while the Usage page switches metrics, so the Ledger pickers stay where they were. */
export const ledgerUsagePeriodAtom = Atom.make<FleetUsagePeriod>("7d").pipe(
  Atom.keepAlive,
  Atom.withLabel("usage-ledger:period"),
);
export const ledgerUsageGroupByAtom = Atom.make<FleetUsageGroupBy>("project").pipe(
  Atom.keepAlive,
  Atom.withLabel("usage-ledger:group-by"),
);

// Past 90 days only daily rollups remain, and a year of days is too many points.
export const LEDGER_USAGE_BUCKET: Record<FleetUsagePeriod, FleetUsageBucket> = {
  "24h": "hour",
  "7d": "day",
  "30d": "day",
  "90d": "week",
  "365d": "week",
};

interface FleetLedgerQuery {
  readonly environmentIds: ReadonlyArray<EnvironmentId>;
  readonly period: FleetUsagePeriod;
  readonly groupBy: FleetUsageGroupBy;
}

interface FleetLedgerAnswers {
  readonly answers: ReadonlyArray<LedgerAnswer>;
  /** Machines still expected to answer. */
  readonly waiting: ReadonlyArray<EnvironmentId>;
  /** Machines the totals leave out: unreachable, unreadable by this session, or failed. */
  readonly missing: ReadonlyArray<EnvironmentId>;
}

const fleetLedgerAnswersFamily = Atom.family((key: string) => {
  const { environmentIds, period, groupBy } = JSON.parse(key) as FleetLedgerQuery;
  const input = { period, groupBy, bucket: LEDGER_USAGE_BUCKET[period] };
  return Atom.make((get): FleetLedgerAnswers => {
    const connected = new Set(get(environmentSummaries.connectedEnvironmentIdsAtom));
    const answers: LedgerAnswer[] = [];
    const waiting: EnvironmentId[] = [];
    const missing: EnvironmentId[] = [];
    for (const environmentId of environmentIds) {
      const session = get(environmentSession.sessionStateAtom(environmentId));
      const result = sessionHasScope(session, AuthOrchestrationReadScope)
        ? get(ledgerUsageOverview({ environmentId, input }))
        : null;
      const overview = result === null ? null : AsyncResult.getOrElse(result, () => null);
      if (overview !== null) {
        answers.push({ environmentId, overview });
      } else if (
        !connected.has(environmentId) ||
        sessionDeniesScope(session, AuthOrchestrationReadScope) ||
        (result?._tag === "Failure" && !result.waiting)
      ) {
        missing.push(environmentId);
      } else {
        waiting.push(environmentId);
      }
    }
    return { answers, waiting, missing };
  }).pipe(Atom.withLabel(`usage-ledger:fleet:${key}`));
});

/** Every machine's own ledger for one question, and which of them have not answered it. */
export const fleetLedgerAnswersAtom = (query: FleetLedgerQuery) =>
  fleetLedgerAnswersFamily(JSON.stringify(query));

export type LedgerThread =
  | { readonly state: "known"; readonly title: string; readonly projectId: ProjectId | null }
  /** `private`: the machine hides tagged threads, and this may be one. */
  | { readonly state: "loading" | "deleted" | "private" | "unknown" };

const ledgerThreadsFamily = Atom.family((key: string) => {
  const refs = JSON.parse(key) as ReadonlyArray<ScopedThreadRef>;
  return Atom.make((get): ReadonlyMap<string, LedgerThread> => {
    const threads = new Map<string, LedgerThread>();
    if (refs.length === 0) return threads;
    const hidden = get(environmentThreadShells.hiddenThreadKeysAtom);
    const unlisted = new Map<EnvironmentId, ThreadId[]>();
    for (const ref of refs) {
      const shell = get(environmentThreadShells.quietThreadShellAtom(ref));
      if (hidden.has(threadKey(ref))) {
        threads.set(threadKey(ref), { state: "private" });
      } else if (shell !== null) {
        threads.set(threadKey(ref), {
          state: "known",
          title: shell.title,
          projectId: shell.projectId,
        });
      } else if (get(serverEnvironment.hiddenThreadTagsAtom(ref.environmentId)) !== null) {
        // Shells leave older threads out, and with them the tags that would say to hide one.
        threads.set(threadKey(ref), { state: "private" });
      } else {
        unlisted.set(ref.environmentId, [...(unlisted.get(ref.environmentId) ?? []), ref.threadId]);
      }
    }
    for (const [environmentId, threadIds] of unlisted) {
      const result = get(
        orchestrationEnvironment.threadLinkMetadata({ environmentId, input: { threadIds } }),
      );
      const found = AsyncResult.getOrElse(result, () => null);
      for (const threadId of threadIds) {
        const metadata = found !== null && Object.hasOwn(found, threadId) ? found[threadId] : null;
        threads.set(
          threadKey({ environmentId, threadId }),
          metadata
            ? { state: "known", title: metadata.title, projectId: metadata.projectId }
            : {
                state:
                  found !== null ? "deleted" : result._tag === "Failure" ? "unknown" : "loading",
              },
        );
      }
    }
    return threads;
  }).pipe(Atom.withLabel("usage-ledger:threads"));
});

/** Titles and projects of the threads on screen, asked for in one read per machine. */
export const ledgerThreadsAtom = (refs: ReadonlyArray<ScopedThreadRef>) =>
  ledgerThreadsFamily(JSON.stringify(refs));
