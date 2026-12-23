/**
 * A provider revokes an access token the moment it is renewed, so a turn still running on the old
 * one fails with `auth`. Such a turn is a renewal interruption, not a failure: it settles as
 * cancelled, so no cooldown or fallback follows, and resumes once on the renewed sign-in through
 * restart continuation.
 */
import {
  type AccountId,
  type AccountKind,
  type AccountRecord,
  accountIdOfInstance,
  accountInstanceId,
  CommandId,
  type OrchestrationV2Run,
} from "@noli/contracts";
import type * as ProviderAdapter from "@noli/provider-core/server/ProviderAdapter";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Stream from "effect/Stream";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as FleetSecretSync from "../fleet/FleetSecretSync.ts";
import { antigravityExpiresAt } from "../provider/antigravityRefresh.ts";
import { claudeExpiresAt } from "../provider/claudeRefresh.ts";
import { codexExpiresAt } from "../provider/codexRefresh.ts";
import * as EventSink from "./EventSink.ts";
import * as ProviderSessionManager from "./ProviderSessionManager.ts";

/** [ASSUMED] How long a machine that does not renew the account waits for the renewed token to arrive. */
export const RENEWAL_WAIT = Duration.minutes(2);

export interface RoutedProviderEvent {
  readonly event: ProviderAdapter.ProviderAdapterEvent;
  readonly accepted: boolean;
}

type ProviderTerminalEvent = Extract<
  ProviderAdapter.ProviderAdapterEvent,
  { readonly type: "turn.terminal" }
>;

export type RenewalRun = Pick<
  OrchestrationV2Run,
  "id" | "threadId" | "providerInstanceId" | "restartContinuationOfRunId"
>;

export type RenewalSession = Pick<
  ProviderAdapter.ProviderAdapterSessionRuntime,
  "providerSessionId" | "credentialChanged" | "credentialRenewedInPlace" | "credentialIgnored"
>;

/**
 * The account whose renewal may have ended this event's root turn. A dropped prompt never ran, so
 * nothing resumes.
 */
export function renewalCandidate(
  routed: RoutedProviderEvent,
  run: RenewalRun,
): { readonly terminal: ProviderTerminalEvent; readonly accountId: AccountId } | undefined {
  const { event } = routed;
  if (
    !routed.accepted ||
    event.type !== "turn.terminal" ||
    event.status !== "failed" ||
    event.failure.reason !== "auth" ||
    event.promptDropped === true
  )
    return undefined;
  const accountId = accountIdOfInstance(run.providerInstanceId);
  return accountId === undefined ? undefined : { terminal: event, accountId };
}

/**
 * The failed terminal as a cancelled one, which leaves no error item and moves nothing. The agents
 * of a process that stays go on, and its continuation could not take them over.
 */
export function asRenewalInterruption(
  terminal: ProviderTerminalEvent,
  processStays: boolean,
): ProviderTerminalEvent {
  return {
    type: "turn.terminal",
    driver: terminal.driver,
    providerThreadId: terminal.providerThreadId,
    providerTurnId: terminal.providerTurnId,
    runOrdinal: terminal.runOrdinal,
    status: "cancelled",
    failure: null,
    threadDisposition: terminal.threadDisposition,
    ...(processStays && terminal.childTurnsContinue === true ? { childTurnsContinue: true } : {}),
    ...(terminal.retainedRuntimeRequestIds === undefined
      ? {}
      : { retainedRuntimeRequestIds: terminal.retainedRuntimeRequestIds }),
  };
}

const generationOf = (accounts: ReadonlyArray<AccountRecord>, accountId: AccountId) =>
  accounts.find((account) => account.id === accountId)?.credentialGeneration;

/** When a renewable sign-in of each kind expires, as its refresher reads it. */
const SIGN_IN_EXPIRES_AT: Partial<Record<AccountKind, (credential: Uint8Array) => number | null>> =
  {
    claude: claudeExpiresAt,
    codex: codexExpiresAt,
    antigravity: antigravityExpiresAt,
  };

export class RenewalResume extends Context.Service<
  RenewalResume,
  {
    /**
     * Ingests a provider event. A root turn that failed with `auth` after its account's sign-in
     * was renewed is ingested as cancelled; its continuation is then queued and the session
     * released, so the continuation launches with the renewed sign-in.
     */
    readonly ingest: <E, R>(input: {
      readonly routed: RoutedProviderEvent;
      readonly run: RenewalRun;
      readonly session: RenewalSession;
      readonly ingest: (routed: RoutedProviderEvent) => Effect.Effect<void, E, R>;
    }) => Effect.Effect<void, E, R>;
  }
>()("noli/orchestration-v2/RenewalResume") {}

export const make = Effect.gen(function* () {
  const accounts = yield* AccountStore.AccountStore;
  const fleet = yield* FleetSecretSync.FleetSecretSync;
  const sessions = yield* ProviderSessionManager.ProviderSessionManagerV2;
  const eventSink = yield* EventSink.EventSinkV2;
  const scope = yield* Effect.scope;

  const holderSignInExpired = Effect.fnUntraced(function* (
    accountId: AccountId,
    kind: AccountKind,
  ) {
    const expiresAtOf = SIGN_IN_EXPIRES_AT[kind];
    if (expiresAtOf === undefined) return false;
    const sealed = yield* fleet.sealedCredential(accountId).pipe(
      Effect.catch((cause) =>
        Effect.logWarning("orchestration-v2.renewal-resume.sealed-credential-unreadable", {
          accountId,
          cause,
        }).pipe(Effect.as(Option.none<Uint8Array>())),
      ),
    );
    if (Option.isNone(sealed)) return false;
    const expiresAt = expiresAtOf(sealed.value);
    sealed.value.fill(0);
    return expiresAt !== null && expiresAt <= (yield* Clock.currentTimeMillis);
  });

  // Another machine renews the account; its token reaches this one with the next replication.
  const renewedElsewhereWithin = Effect.fn("RenewalResume.renewedElsewhereWithin")(function* (
    accountId: AccountId,
  ) {
    const right = yield* fleet.refreshRight(accountId).pipe(
      Effect.asSome,
      Effect.catch((cause) =>
        Effect.logWarning("orchestration-v2.renewal-resume.refresh-right-unreadable", {
          accountId,
          cause,
        }).pipe(Effect.as(Option.none())),
      ),
    );
    if (Option.isNone(right) || right.value._tag !== "Peer") return false;
    const account = (yield* accounts.list).find((candidate) => candidate.id === accountId);
    if (account === undefined) return false;
    const before = account.credentialGeneration;
    // A holder that let its own sign-in expire is not renewing it: no token is on its way.
    if (yield* holderSignInExpired(accountId, account.kind)) return false;
    const renewed = yield* accounts.changes.pipe(
      Stream.filter((current) => (generationOf(current, accountId) ?? before) > before),
      Stream.runHead,
      Effect.timeoutOption(RENEWAL_WAIT),
    );
    return Option.isSome(Option.flatten(renewed));
  });

  /** The process has the current sign-in, and only the turn that failed still ran on the last one. */
  const renewedInPlace = Effect.fnUntraced(function* (session: RenewalSession) {
    if (session.credentialChanged !== undefined && (yield* session.credentialChanged)) return false;
    return yield* session.credentialRenewedInPlace ?? Effect.succeed(false);
  });

  const credentialRenewed = Effect.fn("RenewalResume.credentialRenewed")(function* (
    session: RenewalSession,
    run: RenewalRun,
    accountId: AccountId,
  ) {
    const ignored = session.credentialIgnored ?? Effect.succeed(false);
    // A run chain resumes after a renewal at most once. Only a process that ignored its new
    // sign-in earns another: its replacement launches with it, so that cannot happen twice.
    if (run.restartContinuationOfRunId !== undefined)
      return !(yield* renewedInPlace(session)) && (yield* ignored);
    if (session.credentialChanged !== undefined && (yield* session.credentialChanged)) return true;
    if (yield* renewedInPlace(session)) return true;
    if (yield* renewedElsewhereWithin(accountId)) return true;
    return yield* ignored;
  });

  // A provider revokes the old token as it renews, so a process that waits for its next turn to
  // hear of it loses the subagents that make a request before then.
  const generations = new Map(
    (yield* accounts.list).map((account) => [account.id, account.credentialGeneration] as const),
  );
  yield* accounts.changes.pipe(
    Stream.runForEach((current) =>
      Effect.forEach(
        current,
        ({ id, credentialGeneration }) => {
          const before = generations.get(id);
          generations.set(id, credentialGeneration);
          return before === undefined || before >= credentialGeneration
            ? Effect.void
            : sessions.renewCredentials(accountInstanceId(id));
        },
        { discard: true },
      ),
    ),
    Effect.forkIn(scope),
  );

  const ingest = Effect.fnUntraced(function* <E, R>(input: {
    readonly routed: RoutedProviderEvent;
    readonly run: RenewalRun;
    readonly session: RenewalSession;
    readonly ingest: (routed: RoutedProviderEvent) => Effect.Effect<void, E, R>;
  }) {
    const candidate = renewalCandidate(input.routed, input.run);
    if (
      candidate === undefined ||
      !(yield* credentialRenewed(input.session, input.run, candidate.accountId))
    )
      return yield* input.ingest(input.routed);
    const { terminal, accountId } = candidate;
    const processStays = yield* renewedInPlace(input.session);
    yield* Effect.logInfo("orchestration-v2.renewal-resume.interrupted", {
      threadId: input.run.threadId,
      runId: input.run.id,
      accountId,
    });
    // Read first: settling the run ends its agents' records. Recorded before the continuation is
    // queued, which tells the agent what its latest run lost.
    const recordEndedWork = processStays
      ? Effect.void
      : yield* sessions.retireForRenewal({
          providerSessionId: input.session.providerSessionId,
          threadId: input.run.threadId,
          ownProviderThreadIds: [terminal.providerThreadId],
          throughRunOrdinal: terminal.runOrdinal,
        });
    yield* input.ingest({ event: asRenewalInterruption(terminal, processStays), accepted: true });
    yield* recordEndedWork;
    // Queued after the run settled, which the continuation requires of its source.
    yield* eventSink
      .writeWithEffects({
        events: [],
        effects: [
          {
            id: `effect:restart-continuation:${input.run.id}`,
            commandId: CommandId.make(`command:renewal-continuation:${input.run.id}`),
            threadId: input.run.threadId,
            request: {
              type: "provider-runtime.continue",
              sourceRunId: input.run.id,
              cause: "credential_renewed",
            },
          },
        ],
      })
      .pipe(
        Effect.catchCause((cause) =>
          Effect.logError("orchestration-v2.renewal-resume.continuation-not-queued", {
            runId: input.run.id,
            cause,
          }),
        ),
      );
    if (processStays) return;
    // Releasing fails this run's own event subscription, so it cannot wait inside its ingestion.
    // Background work would otherwise keep the old process, and its revoked token, alive.
    yield* sessions
      .releaseUnlessBusy({
        providerSessionId: input.session.providerSessionId,
        ownProviderThreadIds: [terminal.providerThreadId],
        throughRunOrdinal: terminal.runOrdinal,
        reason: "credential_changed",
      })
      .pipe(
        Effect.catchCause((cause) =>
          Effect.logWarning("orchestration-v2.renewal-resume.release-failed", {
            providerSessionId: input.session.providerSessionId,
            cause,
          }),
        ),
        Effect.forkIn(scope),
      );
  });

  return RenewalResume.of({ ingest });
});

export const layer = Layer.effect(RenewalResume, make);
