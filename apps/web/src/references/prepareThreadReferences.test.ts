import {
  EnvironmentId,
  ThreadContextRecord,
  ThreadId,
  ThreadReferenceError,
  ThreadReferenceGrant,
  type ThreadReferenceEndpoint,
} from "@noli/contracts";
import * as Schema from "effect/Schema";
import { describe, expect, it } from "vite-plus/test";

import {
  prepareThreadReferences,
  type ThreadReferenceCalls,
  type ThreadReferenceSource,
  withThreadReferences,
} from "./prepareThreadReferences";

const DEST_ENV = EnvironmentId.make("env-laptop");
const DEST_THREAD = ThreadId.make("thread-here");
const STUDIO = EnvironmentId.make("env-studio");
const VPS = EnvironmentId.make("env-vps");
const DEST_MACHINE = "b".repeat(64);
const decodeGrant = Schema.decodeUnknownSync(ThreadReferenceGrant);
const decodeThreadRecord = Schema.decodeUnknownSync(ThreadContextRecord);

const endpoint: ThreadReferenceEndpoint = {
  environmentId: DEST_ENV,
  machineId: DEST_MACHINE,
  threadId: DEST_THREAD,
};

const source = (environmentId: EnvironmentId, threadId: string): ThreadReferenceSource => ({
  environmentId,
  threadId: ThreadId.make(threadId),
  title: `Title of ${threadId}`,
});

const grantFor = (from: ThreadReferenceSource, digit: string, destination = endpoint) =>
  decodeGrant({
    referenceId: digit.repeat(64),
    source: {
      environmentId: from.environmentId,
      machineId: (from.environmentId === STUDIO ? "c" : "d").repeat(64),
      threadId: from.threadId,
    },
    destination,
    controllerId: "local",
    controllerGeneration: "",
    expiresAtMs: 600_000,
  });

/** Answers like two honest machines unless a test overrides a call; logs every call made. */
function fakeCalls(overrides: Partial<ThreadReferenceCalls> = {}) {
  const log: string[] = [];
  const issued = new Map<string, ThreadReferenceGrant>();
  let next = 1;
  const calls: ThreadReferenceCalls = {
    prepare: async (environmentId, input) => {
      log.push(`prepare ${environmentId} ${input.threadId}`);
      return overrides.prepare?.(environmentId, input) ?? endpoint;
    },
    delegate: async (environmentId, input) => {
      log.push(`delegate ${environmentId} ${input.threadId}`);
      if (overrides.delegate) return overrides.delegate(environmentId, input);
      const grant = grantFor(
        source(environmentId, input.threadId),
        String(next++),
        input.destination,
      );
      issued.set(grant.referenceId, grant);
      return grant;
    },
    activate: async (environmentId, input) => {
      log.push(`activate ${environmentId} ${input.referenceId[0]}`);
      if (overrides.activate) return overrides.activate(environmentId, input);
      return issued.get(input.referenceId)!;
    },
    revoke: async (environmentId, input) => {
      log.push(`revoke ${environmentId} ${input.threadId} ${input.referenceId[0]}`);
    },
  };
  return { calls, log };
}

const destination = { environmentId: DEST_ENV, threadId: DEST_THREAD };

describe("prepareThreadReferences", () => {
  it("writes each grant into its records and drops a reference copied from another message", async () => {
    const studio = source(STUDIO, "thread-studio");
    const { calls, log } = fakeCalls();
    const outcome = await prepareThreadReferences({
      destination,
      sources: [studio, studio],
      calls,
      isCurrent: () => true,
    });
    expect(outcome.ok).toBe(true);
    if (!outcome.ok) return;
    // The same thread mentioned twice shares one grant.
    expect(log).toEqual([
      `prepare ${DEST_ENV} ${DEST_THREAD}`,
      `delegate ${STUDIO} thread-studio`,
      `activate ${DEST_ENV} 1`,
    ]);

    const record = (contextId: string, environmentId: EnvironmentId, threadId: string) =>
      decodeThreadRecord({
        version: 1,
        contextId,
        kind: "thread",
        label: threadId,
        environmentId,
        threadId,
        title: threadId,
        referenceId: "e".repeat(64),
      });
    const { threadContexts } = withThreadReferences(
      {
        threadContexts: [
          record("ctx_thread_a", STUDIO, "thread-studio"),
          record("ctx_thread_b", DEST_ENV, "thread-local"),
        ],
        replyTo: null,
      },
      outcome.grants,
    );
    expect(threadContexts.map((entry) => entry.referenceId)).toEqual(["1".repeat(64), undefined]);
    expect("referenceId" in threadContexts[1]!).toBe(false);
  });

  it("refuses a grant naming other threads or machines, and revokes it", async () => {
    const studio = source(STUDIO, "thread-studio");
    const elsewhere = { ...endpoint, threadId: ThreadId.make("thread-other") };
    const { calls, log } = fakeCalls({
      delegate: async () => grantFor(studio, "7", elsewhere),
    });
    const outcome = await prepareThreadReferences({
      destination,
      sources: [studio],
      calls,
      isCurrent: () => true,
    });
    expect(outcome).toEqual({ ok: false, source: studio, reason: "denied" });
    expect(log).not.toContain(`activate ${DEST_ENV} 7`);
    expect(log).toContain(`revoke ${STUDIO} thread-studio 7`);

    // An import answering with another grant than the one issued is refused too.
    const swapped = fakeCalls({
      activate: async () => grantFor(source(VPS, "thread-vps"), "8"),
    });
    const imported = await prepareThreadReferences({
      destination,
      sources: [studio],
      calls: swapped.calls,
      isCurrent: () => true,
    });
    expect(imported).toEqual({ ok: false, source: studio, reason: "denied" });
    expect(swapped.log).toEqual(
      expect.arrayContaining([
        `revoke ${STUDIO} thread-studio 1`,
        `revoke ${DEST_ENV} ${DEST_THREAD} 1`,
      ]),
    );
  });

  it("revokes the grants already issued when another one fails", async () => {
    const studio = source(STUDIO, "thread-studio");
    const vps = source(VPS, "thread-vps");
    const { promise: vpsAsked, resolve: releaseVps } = Promise.withResolvers<void>();
    const honest = fakeCalls();
    const { calls, log } = fakeCalls({
      delegate: async (environmentId, input) => {
        if (environmentId === VPS) {
          // Fails only once the studio's grant was issued and imported.
          await vpsAsked;
          throw new ThreadReferenceError({ reason: "unavailable" });
        }
        return honest.calls.delegate(environmentId, input);
      },
      activate: async (environmentId, input) => {
        const grant = await honest.calls.activate(environmentId, input);
        releaseVps();
        return grant;
      },
    });
    const outcome = await prepareThreadReferences({
      destination,
      sources: [studio, vps],
      calls,
      isCurrent: () => true,
    });
    expect(outcome).toEqual({ ok: false, source: vps, reason: "unavailable" });
    expect(log).toEqual(
      expect.arrayContaining([
        `revoke ${STUDIO} thread-studio 1`,
        `revoke ${DEST_ENV} ${DEST_THREAD} 1`,
      ]),
    );
  });

  it("stops and revokes when the conversation changes between steps", async () => {
    const studio = source(STUDIO, "thread-studio");
    let current = true;
    const honest = fakeCalls();
    const { calls, log } = fakeCalls({
      delegate: async (environmentId, input) => {
        const grant = await honest.calls.delegate(environmentId, input);
        current = false;
        return grant;
      },
    });
    const outcome = await prepareThreadReferences({
      destination,
      sources: [studio],
      calls,
      isCurrent: () => current,
    });
    expect(outcome).toEqual({ ok: false, source: studio, reason: "cancelled" });
    expect(log.some((entry) => entry.startsWith("activate"))).toBe(false);
    expect(log).toContain(`revoke ${STUDIO} thread-studio 1`);
  });
});
