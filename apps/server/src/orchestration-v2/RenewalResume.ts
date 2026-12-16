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
  readonly event: ProviderAdapter.ProviderAdapterV2Event;
  readonly accepted: boolean;
}

type ProviderTerminalEvent = Extract<
  ProviderAdapter.ProviderAdapterV2Event,
  { readonly type: "turn.terminal" }
>;

export type RenewalRun = Pick<
  OrchestrationV2Run,
  "id" | "threadId" | "providerInstanceId" | "restartContinuationOfRunId"
>;

export type RenewalSession = Pick<
  ProviderAdapter.ProviderAdapterV2SessionRuntime,
  "providerSessionId" | "credentialChanged"
>;

/**
 * The account whose renewal may have ended this event's root turn. A continuation never qualifies,
 * so a run chain resumes after a renewal at most once; a dropped prompt never ran, so nothing resumes.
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
    event.promptDropped === true ||
    run.restartContinuationOfRunId !== undefined
  )
    return undefined;
  const accountId = accountIdOfInstance(run.providerInstanceId);
  return accountId === undefined ? undefined : { terminal: event, accountId };
}

/** The failed terminal as a cancelled one, which leaves no error item and moves nothing. */
export function asRenewalInterruption(terminal: ProviderTerminalEvent): ProviderTerminalEvent {
  return {
    type: "turn.terminal",
    driver: terminal.driver,
    providerThreadId: terminal.providerThreadId,
    providerTurnId: terminal.providerTurnId,
    runOrdinal: terminal.runOrdinal,
    status: "cancelled",
    failure: null,
    threadDisposition: terminal.threadDisposition,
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

  const credentialRenewed = Effect.fn("RenewalResume.credentialRenewed")(function* (
    session: RenewalSession,
    accountId: AccountId,
  ) {
    if (session.credentialChanged !== undefined && (yield* session.credentialChanged)) return true;
    return yield* renewedElsewhereWithin(accountId);
  });

  const ingest = Effect.fnUntraced(function* <E, R>(input: {
    readonly routed: RoutedProviderEvent;
    readonly run: RenewalRun;
    readonly session: RenewalSession;
    readonly ingest: (routed: RoutedProviderEvent) => Effect.Effect<void, E, R>;
  }) {
    const candidate = renewalCandidate(input.routed, input.run);
    if (candidate === undefined || !(yield* credentialRenewed(input.session, candidate.accountId)))
      return yield* input.ingest(input.routed);
    const { terminal, accountId } = candidate;
    yield* Effect.logInfo("orchestration-v2.renewal-resume.interrupted", {
      threadId: input.run.threadId,
      runId: input.run.id,
      accountId,
    });
    yield* input.ingest({ event: asRenewalInterruption(terminal), accepted: true });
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
