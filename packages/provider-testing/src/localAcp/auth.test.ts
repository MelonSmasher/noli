import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import { ProviderInstanceId, type ProviderAuthState } from "@noli/contracts";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import type * as AcpSchema from "effect-acp/compat";
import { AcpRequestError } from "effect-acp/errors";

import { LocalAcpSettings } from "@noli/provider-core/localAcp/settings";
import { makeLocalAcpAuth } from "./server/auth.ts";

const decodeSettings = Schema.decodeSync(LocalAcpSettings);
const instanceId = ProviderInstanceId.make("local-acp-auth-test");
const agentMethod = { id: "browser", name: "Browser", type: "agent" as const };
const terminalMethod = { id: "terminal", name: "Terminal", type: "terminal" as const };
const services = Layer.mergeAll(NodeServices.layer, NodeCrypto.layer);

const makeHarness = (
  methods: ReadonlyArray<AcpSchema.AuthMethod>,
  options: {
    readonly failVerification?: boolean;
    readonly authenticateError?: AcpRequestError;
  } = {},
) =>
  Effect.gen(function* () {
    const verify = yield* Deferred.make<void>();
    const changed: boolean[] = [];
    const authenticated: string[] = [];
    const controller = yield* makeLocalAcpAuth({
      instanceId,
      // The harness replaces the runtime, so the executable only has to resolve.
      settings: decodeSettings({ commandPath: process.execPath }),
      cwd: "/workspace",
      environment: process.env,
      onChanged: (value) =>
        Effect.sync(() => {
          changed.push(value);
        }),
      makeRuntime: () =>
        Effect.sync(() => {
          const initialized: AcpSchema.InitializeResponse = {
            protocolVersion: 2,
            agentCapabilities: {},
            authMethods: [...methods],
          };
          return {
            initialize: () => Effect.succeed(initialized),
            authenticate: (methodId: string) =>
              Effect.gen(function* () {
                authenticated.push(methodId);
                if (options.authenticateError !== undefined) {
                  return yield* options.authenticateError;
                }
              }),
            start: () =>
              Effect.gen(function* () {
                yield* Deferred.await(verify);
                if (options.failVerification)
                  return yield* new AcpRequestError({
                    method: "session/new",
                    code: -32000,
                    errorMessage: "Authentication required",
                  });
                return {
                  sessionId: "verified",
                  initializeResult: initialized,
                  sessionSetupResult: { sessionId: "verified" },
                  modelConfigId: undefined,
                };
              }),
            logout: Effect.succeed({}),
          };
        }),
    });
    const state = (predicate: (state: ProviderAuthState) => boolean) =>
      controller
        .subscribe("owner")
        .pipe(Stream.filter(predicate), Stream.runHead, Effect.map(Option.getOrThrow));
    const phase = (phase: ProviderAuthState["phase"]) => state((value) => value.phase === phase);
    return { controller, verify, changed, authenticated, phase, state };
  });

it.effect("offers agent methods and leaves out terminal logins", () =>
  Effect.gen(function* () {
    const h = yield* makeHarness([agentMethod, terminalMethod]);
    const ready = yield* h.state((value) => (value.methods?.length ?? 0) > 0);
    assert.deepEqual(
      ready.methods?.map((method) => method.id),
      ["browser"],
    );
  }).pipe(Effect.scoped, Effect.provide(services)),
);

it.effect("authenticates with the agent method and reports the change after verification", () =>
  Effect.gen(function* () {
    const h = yield* makeHarness([agentMethod]);
    yield* h.state((value) => (value.methods?.length ?? 0) > 0);
    yield* h.controller.start("owner", Effect.void, "browser");
    yield* h.phase("verifying");
    yield* Deferred.succeed(h.verify, undefined);
    yield* h.phase("succeeded");
    assert.deepEqual(h.authenticated, ["browser"]);
    assert.deepEqual(h.changed, [true]);
  }).pipe(Effect.scoped, Effect.provide(services)),
);

it.effect("surfaces the agent error message when authenticate fails with AcpRequestError", () =>
  Effect.gen(function* () {
    const h = yield* makeHarness([agentMethod], {
      authenticateError: new AcpRequestError({
        method: "authenticate",
        code: -32000,
        errorMessage: "Connect to the VPN, then sign in again.",
      }),
    });
    yield* h.state((value) => (value.methods?.length ?? 0) > 0);
    yield* h.controller.start("owner", Effect.void, "browser");
    const failed = yield* h.phase("failed");
    assert.strictEqual(
      failed.message,
      "The ACP agent could not complete sign-in. Connect to the VPN, then sign in again.",
    );
    assert.deepEqual(h.changed, []);
  }).pipe(Effect.scoped, Effect.provide(services)),
);

it.effect("surfaces error.data.details when authenticate fails with a generic message", () =>
  Effect.gen(function* () {
    const details =
      "Missing API key for openai auth. Provide an API key via settings (security.auth.apiKey), or set the environment variable 'OPENAI_API_KEY'.";
    const h = yield* makeHarness([agentMethod], {
      authenticateError: new AcpRequestError({
        method: "authenticate",
        code: -32603,
        errorMessage: "Internal error",
        data: { details },
      }),
    });
    yield* h.state((value) => (value.methods?.length ?? 0) > 0);
    yield* h.controller.start("owner", Effect.void, "browser");
    const failed = yield* h.phase("failed");
    assert.include(failed.message, details);
    assert.deepEqual(h.changed, []);
  }).pipe(Effect.scoped, Effect.provide(services)),
);

it.effect("keeps whole characters when it shortens a long agent error", () =>
  Effect.gen(function* () {
    const detail = "Could not reach the demo sign-in server.";
    // The key emoji straddles the 500-unit limit.
    const diagnostic = `${`${detail} ${"Connection refused. ".repeat(26)}`.slice(0, 499)}🔑 Try again.`;
    const h = yield* makeHarness([agentMethod], {
      authenticateError: new AcpRequestError({
        method: "authenticate",
        code: -32603,
        errorMessage: diagnostic,
      }),
    });
    yield* h.state((value) => (value.methods?.length ?? 0) > 0);
    yield* h.controller.start("owner", Effect.void, "browser");
    const failed = yield* h.phase("failed");
    assert.strictEqual(
      failed.message,
      `The ACP agent could not complete sign-in. ${diagnostic.slice(0, 499)}…`,
    );
  }).pipe(Effect.scoped, Effect.provide(services)),
);

it.effect("does not report authentication when post-sign-in verification fails", () =>
  Effect.gen(function* () {
    const h = yield* makeHarness([agentMethod], { failVerification: true });
    yield* h.state((value) => (value.methods?.length ?? 0) > 0);
    yield* h.controller.start("owner", Effect.void, "browser");
    yield* h.phase("verifying");
    yield* Deferred.succeed(h.verify, undefined);
    const failed = yield* h.phase("failed");
    assert.strictEqual(
      failed.message,
      "The provider could not create a session after sign-in. Authentication required",
    );
    assert.deepEqual(h.changed, []);
  }).pipe(Effect.scoped, Effect.provide(services)),
);
