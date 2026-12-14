import * as Schema from "effect/Schema";

import { EnvironmentId, NonNegativeInt, ThreadId } from "./baseSchemas.ts";

/**
 * A live reference lets the agent in one thread read another thread's history, possibly on
 * another machine. The source machine issues a grant scoped to one destination thread; it
 * authorizes reads only once a message in that thread carrying the reference reached the agent.
 */

export const THREAD_REFERENCE_MAX_READ_ITEMS = 50;
export const THREAD_REFERENCE_LOCAL_MACHINE_PREFIX = "local:";

/** 64 random lowercase hex characters, chosen by the source. */
export const ThreadReferenceId = Schema.String.check(Schema.isPattern(/^[0-9a-f]{64}$/)).pipe(
  Schema.brand("ThreadReferenceId"),
);
export type ThreadReferenceId = typeof ThreadReferenceId.Type;

/**
 * The Mesh helper's instance id (its key's fingerprint, which the helper pins on every
 * request), or `local:<environmentId>` for a server that has no Mesh identity.
 */
export const ThreadReferenceMachineId = Schema.String.check(
  Schema.isPattern(/^(?:[0-9a-f]{64}|local:[^\s]{1,256})$/),
);
export type ThreadReferenceMachineId = typeof ThreadReferenceMachineId.Type;

const BoundedThreadId = ThreadId.check(Schema.isMaxLength(256));

/** Public identities only, never an address. */
export const ThreadReferenceEndpoint = Schema.Struct({
  environmentId: EnvironmentId.check(Schema.isMaxLength(256)),
  machineId: ThreadReferenceMachineId,
  threadId: BoundedThreadId,
});
export type ThreadReferenceEndpoint = typeof ThreadReferenceEndpoint.Type;

/** Immutable once issued. `controllerId` is `local` or the Mesh controller that asked for it. */
export const ThreadReferenceGrant = Schema.Struct({
  referenceId: ThreadReferenceId,
  source: ThreadReferenceEndpoint,
  destination: ThreadReferenceEndpoint,
  controllerId: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(256)),
  /** The Mesh pairing generation of the controller; empty for `local`. */
  controllerGeneration: Schema.String.check(Schema.isMaxLength(256)),
  expiresAtMs: NonNegativeInt,
});
export type ThreadReferenceGrant = typeof ThreadReferenceGrant.Type;

const closed = { onExcessProperty: "error" } as const;
export const decodeThreadReferenceGrant = Schema.decodeUnknownExit(ThreadReferenceGrant, closed);
export const decodeThreadReferenceEndpoint = Schema.decodeUnknownExit(
  ThreadReferenceEndpoint,
  closed,
);

export const ThreadReferenceState = Schema.Literals([
  "pending",
  "active",
  "revoked",
  "expired",
  "unavailable",
]);
export type ThreadReferenceState = typeof ThreadReferenceState.Type;

export const ThreadReferenceStatus = Schema.Struct({ state: ThreadReferenceState });
export type ThreadReferenceStatus = typeof ThreadReferenceStatus.Type;

export const ThreadReferencePrepareInput = Schema.Struct({ threadId: BoundedThreadId });
export type ThreadReferencePrepareInput = typeof ThreadReferencePrepareInput.Type;

export const ThreadReferenceDelegateInput = Schema.Struct({
  /** The source thread, on the server that answers. */
  threadId: BoundedThreadId,
  destination: ThreadReferenceEndpoint,
});
export type ThreadReferenceDelegateInput = typeof ThreadReferenceDelegateInput.Type;

export const ThreadReferenceActivateInput = Schema.Struct({
  /** The destination thread, on the server that answers. */
  threadId: BoundedThreadId,
  sourceMachineId: ThreadReferenceMachineId,
  referenceId: ThreadReferenceId,
});
export type ThreadReferenceActivateInput = typeof ThreadReferenceActivateInput.Type;

/** `threadId` is either end of the reference, on the server that answers. */
export const ThreadReferenceTarget = Schema.Struct({
  threadId: BoundedThreadId,
  referenceId: ThreadReferenceId,
});
export type ThreadReferenceTarget = typeof ThreadReferenceTarget.Type;

/**
 * `denied`: not authorized for these machines and threads, now or ever.
 * `unavailable`: a machine, its Mesh helper or the network did not answer; retrying may help.
 * `capability`: a machine or its Mesh helper is too old, or has no Mesh identity.
 */
export class ThreadReferenceError extends Schema.TaggedError<ThreadReferenceError>()(
  "ThreadReferenceError",
  { reason: Schema.Literals(["denied", "unavailable", "capability", "limit", "cancelled"]) },
) {
  override get message(): string {
    switch (this.reason) {
      case "denied":
        return "This live reference is not authorized for these machines and threads.";
      case "unavailable":
        return "The referenced machine or its Mesh connection is unavailable.";
      case "capability":
        return "Update Noli on both machines, and turn on Noli Mesh, to reference threads there.";
      case "limit":
        return "Too many live references or reads are in progress.";
      case "cancelled":
        return "The reference read was cancelled or revoked.";
    }
  }
}
