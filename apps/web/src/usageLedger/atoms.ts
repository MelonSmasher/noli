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
import * as Equal from "effect/Equal";
import { AsyncResult, Atom } from "effect/reactivity";

import { connectionAtomRuntime } from "../connection/runtime";
import { orchestrationEnvironment } from "../state/orchestration";
import { environmentSummaries } from "../state/presentation";
import { serverEnvironment } from "../state/server";
import { environmentSession, sessionHasScope } from "../state/session";
import { environmentShell } from "../state/shell";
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
  /** Machines counted from an earlier answer, because they cannot give a new one now. */
  readonly stale: ReadonlyArray<EnvironmentId>;
}

const fleetLedgerAnswersFamily = Atom.family((key: string) => {
  const { environmentIds, period, groupBy } = JSON.parse(key) as FleetLedgerQuery;
  const input = { period, groupBy, bucket: LEDGER_USAGE_BUCKET[period] };
  return Atom.make((get): FleetLedgerAnswers => {
    const connections = new Map(
      get(environmentSummaries.environmentsAtom).map((entry) => [entry.environmentId, entry]),
    );
    const answers: LedgerAnswer[] = [];
    const waiting: EnvironmentId[] = [];
    const missing: EnvironmentId[] = [];
    const stale: EnvironmentId[] = [];
    for (const environmentId of environmentIds) {
      const connection = connections.get(environmentId);
      // Switched off here, so it is not part of what "all" means.
      if (connection === undefined || !connection.isEnabled) continue;
      const session = get(environmentSession.sessionStateAtom(environmentId));
      if (sessionDeniesScope(session, AuthOrchestrationReadScope)) {
        missing.push(environmentId);
        continue;
      }
      const result = sessionHasScope(session, AuthOrchestrationReadScope)
        ? get(ledgerUsageOverview({ environmentId, input }))
        : null;
      const overview = result === null ? null : AsyncResult.getOrElse(result, () => null);
      const connected = connection.connectionState === "connected";
      const failed = session._tag === "Failure" || (result?._tag === "Failure" && !result.waiting);
      // Until its projects arrive, a machine's project ids would read as removed ones.
      const unnamed =
        connected && groupBy === "project" && !get(environmentShell.hasSnapshotAtom(environmentId));
      if (overview !== null && !unnamed) {
        answers.push({ environmentId, overview });
        if (!connected || failed) stale.push(environmentId);
      } else if (
        !failed &&
        (connected ||
          (connection.connectionState === "connecting" && !connection.isExpectedOffline))
      ) {
        waiting.push(environmentId);
      } else {
        missing.push(environmentId);
      }
    }
    return { answers, waiting, missing, stale };
  }).pipe(
    // Sessions and connections republish on their own clocks; the ledger redraws for new answers.
    Atom.withEquality<FleetLedgerAnswers>(Equal.equals),
    Atom.withLabel(`usage-ledger:fleet:${key}`),
  );
});

/** Every machine's own ledger for one question, and which of them have not answered it. */
export const fleetLedgerAnswersAtom = (query: FleetLedgerQuery) =>
  fleetLedgerAnswersFamily(JSON.stringify(query));

export type LedgerThread =
  | { readonly state: "known"; readonly title: string; readonly projectId: ProjectId | null }
  /** `unchecked`: some machine hides tagged threads, and nothing here says whether this is one. */
  | { readonly state: "loading" | "deleted" | "hidden" | "unchecked" | "unknown" };

const ledgerThreadsFamily = Atom.family((key: string) => {
  const refs = JSON.parse(key) as ReadonlyArray<ScopedThreadRef>;
  return Atom.make((get): ReadonlyMap<string, LedgerThread> => {
    const threads = new Map<string, LedgerThread>();
    if (refs.length === 0) return threads;
    const hidden = get(environmentThreadShells.hiddenThreadKeysAtom);
    const hidingAnywhere = get(environmentThreadShells.anyEnvironmentHidingAtom);
    // A thread can be hidden by its parent on another machine, whose settings may still be coming.
    const settingsPending = get(environmentSummaries.environmentsAtom).some(
      ({ environmentId, isEnabled, connectionState }) =>
        isEnabled &&
        (connectionState === "connected" || connectionState === "connecting") &&
        get(serverEnvironment.settingsValueAtom(environmentId)) === null,
    );
    const unlisted = new Map<EnvironmentId, ThreadId[]>();
    for (const ref of refs) {
      const shell = get(environmentThreadShells.quietThreadShellAtom(ref));
      if (hidden.has(threadKey(ref))) {
        threads.set(threadKey(ref), { state: "hidden" });
      } else if (get(serverEnvironment.settingsValueAtom(ref.environmentId)) === null) {
        // The settings say whether this machine hides anything, so no title shows before them.
        threads.set(threadKey(ref), { state: "loading" });
      } else if (shell !== null) {
        threads.set(threadKey(ref), {
          state: "known",
          title: shell.title,
          projectId: shell.projectId,
        });
      } else if (hidingAnywhere) {
        // Shells leave older threads out, and with them the tags and the parent, on any machine,
        // that would say to hide one. `visibleLinkedThreads` keeps the same rule.
        threads.set(threadKey(ref), { state: "unchecked" });
      } else if (settingsPending) {
        threads.set(threadKey(ref), { state: "loading" });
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
  }).pipe(
    Atom.withEquality<ReadonlyMap<string, LedgerThread>>(Equal.equals),
    Atom.withLabel("usage-ledger:threads"),
  );
});

/** Titles and projects of the threads on screen, asked for in one read per machine. */
export const ledgerThreadsAtom = (refs: ReadonlyArray<ScopedThreadRef>) =>
  ledgerThreadsFamily(JSON.stringify(refs));
