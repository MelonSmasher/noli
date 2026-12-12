import { describe, expect, it } from "@effect/vitest";
import { EnvironmentId, type AuthSessionState } from "@t3tools/contracts";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Ref from "effect/Ref";
import * as SubscriptionRef from "effect/SubscriptionRef";
import * as TestClock from "effect/testing/TestClock";

import {
  AVAILABLE_CONNECTION_STATE,
  BearerConnectionTarget,
  type PreparedConnection,
  type PreparedHttpAuthorization,
} from "../connection/model.ts";
import * as EnvironmentRegistry from "../connection/registry.ts";
import * as EnvironmentSupervisor from "../connection/supervisor.ts";
import type * as RpcSession from "../rpc/session.ts";
import { executeAuthenticatedEnvironmentHttpRequest } from "./environmentHttpAuth.ts";
import * as RpcHttp from "../rpc/http.ts";
import { fetchEnvironmentSessionState } from "./session.ts";

const TARGET = new BearerConnectionTarget({
  environmentId: EnvironmentId.make("environment-1"),
  label: "Remote environment",
  connectionId: "connection-1",
});
const PREPARED: PreparedConnection = {
  environmentId: TARGET.environmentId,
  label: TARGET.label,
  httpBaseUrl: "https://previous.example.test",
  socketUrl: "wss://previous.example.test/ws",
  httpAuthorization: { _tag: "Bearer", token: "bearer-token" },
  target: TARGET,
};
const AUTH = {
  policy: "remote-reachable",
  bootstrapMethods: ["one-time-token"],
  sessionMethods: ["dpop-access-token"],
  sessionCookieName: "t3_session",
} satisfies AuthSessionState["auth"];
const SESSION = {
  authenticated: true,
  auth: AUTH,
  scopes: ["orchestration:read", "orchestration:operate"],
  sessionMethod: "dpop-access-token",
} satisfies AuthSessionState;
const UNAUTHENTICATED_SESSION = { authenticated: false, auth: AUTH } satisfies AuthSessionState;

function makeHarness(reply: (requestNumber: number) => Response | Promise<Response>) {
  const calls: Array<{ readonly url: string; readonly init: RequestInit }> = [];
  const fetchFn: typeof fetch = async (request, init) => {
    calls.push({ url: String(request), init: init ?? {} });
    return reply(calls.length);
  };
  return {
    calls,
    httpLayer: RpcHttp.layerRemoteHttpClient(fetchFn),
  };
}

// Resolves "settled" instead of hanging when the load finishes without sending another request.
function nextRequestOrSettled(requests: Queue.Queue<number>, load: Fiber.Fiber<unknown, unknown>) {
  return Effect.raceFirst(
    Queue.take(requests).pipe(Effect.as("sent" as const)),
    Fiber.await(load).pipe(Effect.as("settled" as const)),
  );
}

describe("authenticated environment HTTP requests", () => {
  it.effect(
    "waits longer for session permissions after the environment is too slow to answer",
    () =>
      Effect.gen(function* () {
        const requests = yield* Queue.unbounded<number>();
        let answer: () => void = () => {};
        const answered = new Promise<void>((resolve) => {
          answer = resolve;
        });
        const harness = makeHarness((requestNumber) => {
          Queue.offerUnsafe(requests, requestNumber);
          return requestNumber === 1
            ? new Promise<Response>(() => {})
            : answered.then(() => Response.json(SESSION));
        });
        const load = yield* fetchEnvironmentSessionState({
          prepared: { ...PREPARED, httpAuthorization: { _tag: "Bearer", token: "bearer-token" } },
          timeoutMs: 1_000,
        }).pipe(Effect.provide(harness.httpLayer), Effect.forkChild({ startImmediately: true }));

        yield* Queue.take(requests);
        yield* TestClock.adjust("1 second");
        expect(yield* nextRequestOrSettled(requests, load)).toBe("sent");
        yield* TestClock.adjust("1500 millis");
        answer();

        expect(yield* Fiber.await(load)).toStrictEqual(Exit.succeed(SESSION));
        expect(harness.calls).toHaveLength(2);
      }),
  );

  it.effect.each([
    { name: "cookie", authorization: null },
    { name: "bearer", authorization: { _tag: "Bearer", token: "bearer-token" } },
  ] satisfies ReadonlyArray<{ name: string; authorization: PreparedHttpAuthorization | null }>)(
    "leaves $name sessions unchanged without relay services",
    ({ authorization }) =>
      Effect.gen(function* () {
        const harness = makeHarness(() => Response.json(UNAUTHENTICATED_SESSION));
        const result = yield* fetchEnvironmentSessionState({
          prepared: { ...PREPARED, httpAuthorization: authorization },
        }).pipe(Effect.provide(harness.httpLayer));

        expect(result).toEqual(UNAUTHENTICATED_SESSION);
        expect(harness.calls).toHaveLength(1);
        expect(new Headers(harness.calls[0]!.init.headers).get("authorization")).toBe(
          authorization === null ? null : "Bearer bearer-token",
        );
        expect(harness.calls[0]!.init.credentials).toBe(
          authorization === null ? "include" : undefined,
        );
      }),
  );

  it.effect(
    "checks the HTTP origin when a request cannot reach it, not on HTTP status responses",
    () =>
      Effect.gen(function* () {
        const checks = yield* Ref.make(0);
        const prepared: PreparedConnection = {
          ...PREPARED,
          httpAuthorization: { _tag: "Bearer", token: "bearer-token" },
        };
        const preparedRef = yield* SubscriptionRef.make(Option.some(prepared));
        const supervisor = EnvironmentSupervisor.EnvironmentSupervisor.of({
          target: PREPARED.target,
          state: yield* SubscriptionRef.make(AVAILABLE_CONNECTION_STATE),
          session: yield* SubscriptionRef.make<Option.Option<RpcSession.RpcSession>>(Option.none()),
          prepared: preparedRef,
          connect: Effect.void,
          disconnect: Effect.void,
          retryNow: Effect.void,
          checkHttpOrigin: Ref.update(checks, (count) => count + 1),
        });
        const runSession = (respond: () => Response | Promise<Response>) =>
          fetchEnvironmentSessionState({
            prepared,
            timeoutMs: 1_000,
          }).pipe(
            Effect.provide(RpcHttp.layerRemoteHttpClient(async () => respond())),
            Effect.provideService(EnvironmentSupervisor.EnvironmentSupervisor, supervisor),
            Effect.flip,
          );

        // An HTTP 500 proves the origin answered: do not trigger failover.
        yield* runSession(() => Response.json({ message: "boom" }, { status: 500 }));
        expect(yield* Ref.get(checks)).toBe(0);

        // A network/DNS transport failure on a direct caller triggers an HTTP origin check.
        yield* runSession(() => Promise.reject(new TypeError("Failed to fetch")));
        expect(yield* Ref.get(checks)).toBe(1);

        // A blocked registry lease lock must not delay the caller's timeout, and the detached lookup is bounded.
        const lookupStarted = yield* Deferred.make<void>();
        const lookupInterrupted = yield* Deferred.make<void>();
        const blockedRegistry = EnvironmentRegistry.EnvironmentRegistry.of({
          run: () =>
            Deferred.succeed(lookupStarted, undefined).pipe(
              Effect.andThen(Effect.never),
              Effect.onInterrupt(() => Deferred.succeed(lookupInterrupted, undefined)),
            ),
        } as unknown as EnvironmentRegistry.EnvironmentRegistry["Service"]);
        const blockedTimeoutFiber = yield* executeAuthenticatedEnvironmentHttpRequest({
          prepared,
          method: "GET",
          url: (urls) => urls.session(),
          timeoutMs: 1_000,
          group: "auth",
          request: ({ client, headers }) => client.session({ headers }),
        }).pipe(
          Effect.provide(RpcHttp.layerRemoteHttpClient(() => new Promise<Response>(() => {}))),
          Effect.provideService(EnvironmentRegistry.EnvironmentRegistry, blockedRegistry),
          Effect.flip,
          Effect.forkChild,
        );
        yield* TestClock.adjust("1 second");
        const blockedTimeout = yield* Fiber.join(blockedTimeoutFiber);
        expect(blockedTimeout._tag).toBe("RemoteEnvironmentAuthTimeoutError");
        yield* Deferred.await(lookupStarted);
        yield* TestClock.adjust("5 seconds");
        yield* Deferred.await(lookupInterrupted);
      }).pipe(Effect.provide(TestClock.layer())),
  );
});
