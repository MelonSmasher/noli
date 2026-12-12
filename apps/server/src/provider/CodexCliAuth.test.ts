import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import { ProviderInstanceId, type ProviderAuthState } from "@noli/contracts";
import * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import * as TestProviderHost from "@noli/provider-testing/TestProviderHost";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Stream from "effect/Stream";

import { decodeCodexCredential, parseCodexChatGptAuth } from "./accountApiKey.ts";
import { makeCodexCliAuth } from "./CodexCliAuth.ts";
import { CODEX_CREDENTIAL_NAMESPACE } from "./ProviderCredentialStore.ts";

const instanceId = ProviderInstanceId.make("codex");
const apiKey = "sk-test-secret-value";

const isAlive = (pid: number) => {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
};

const makeHarness = Effect.fn("CodexCliAuth.test.makeHarness")(function* (
  scenario: "complete" | "hang" | "deviceCodeDisabled" | "rejectApiKey",
  options: { readonly missingBinary?: boolean } = {},
) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const dir = yield* fileSystem.makeTempDirectoryScoped({ prefix: "noli-codex-login-" });
  const log = path.join(dir, "requests.jsonl");
  const binaryPath = path.join(dir, "codex");
  const homePath = path.join(dir, "home");
  const signInHomes = path.join(dir, "sign-in");
  yield* fileSystem.makeDirectory(homePath);
  const peer = path.join(import.meta.dirname, "testFixtures", "codexLoginMockPeer.mjs");
  yield* fileSystem.writeFileString(
    binaryPath,
    `#!/bin/sh\nexec "${process.execPath}" "${peer}" "$@"\n`,
  );
  yield* fileSystem.chmod(binaryPath, 0o755);
  let changed = 0;
  const controller = yield* makeCodexCliAuth({
    instanceId,
    credentialKey: "codex:test",
    launch: {
      binaryPath: options.missingBinary ? path.join(dir, "missing-codex") : binaryPath,
      homePath,
      environment: { NOLI_CODEX_LOGIN_LOG: log, NOLI_CODEX_LOGIN_SCENARIO: scenario },
    },
    signInHomes,
    onChanged: Effect.sync(() => {
      changed += 1;
    }),
  });
  const vault = (yield* ProviderHost.ProviderHost).credentials(
    CODEX_CREDENTIAL_NAMESPACE,
    instanceId,
  );
  const phase = (phase: ProviderAuthState["phase"]) =>
    controller.subscribe("owner").pipe(
      Stream.filter((state) => state.phase === phase),
      Stream.runHead,
      Effect.map(Option.getOrThrow),
    );
  const requests = fileSystem.readFileString(log).pipe(
    Effect.map((text) =>
      text
        .trim()
        .split("\n")
        .map((line) => JSON.parse(line) as { method: string; params?: unknown }),
    ),
  );
  const pid = fileSystem.readFileString(`${log}.pid`).pipe(Effect.map(Number));
  const homes = fileSystem
    .readFileString(`${log}.home`)
    .pipe(Effect.map((text) => text.trim().split("\n")));
  return {
    controller,
    phase,
    requests,
    pid,
    homes,
    homePath,
    signInHomes,
    vault: vault.pipe(Effect.flatMap((credentials) => credentials.get)),
    changed: () => changed,
  };
});

const provide = Effect.provide(
  TestProviderHost.layer().pipe(
    Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
  ),
);

it.live("completes ChatGPT browser sign-in on the matching login notification", () =>
  Effect.gen(function* () {
    const h = yield* makeHarness("complete");
    yield* h.controller.start("owner", undefined, undefined, undefined, "server");
    const done = yield* h.phase("succeeded");
    assert.strictEqual(done.credentialOwner, "provider");
    assert.strictEqual(h.changed(), 1);
    const methods = (yield* h.requests).map((request) => request.method);
    assert.deepEqual(methods.slice(1), ["initialized", "account/login/start", "account/read"]);
    assert.deepEqual((yield* h.requests)[2]!.params, { type: "chatgpt" });
  }).pipe(Effect.scoped, provide),
);

it.live("keeps a ChatGPT sign-in in the vault and leaves no full auth.json behind", () =>
  Effect.gen(function* () {
    const fileSystem = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const h = yield* makeHarness("complete");
    yield* h.controller.start("owner", undefined, undefined, undefined, "client");
    yield* h.phase("succeeded");

    const stored = yield* h.vault;
    assert.isTrue(Option.isSome(stored));
    const credential = decodeCodexCredential(Option.getOrThrow(stored));
    assert.strictEqual(credential?.tokens.refresh_token, "refresh-token-1");

    // Codex logged in to a scratch home, not the instance's.
    const [scratchHome] = yield* h.homes;
    assert.notStrictEqual(scratchHome, h.homePath);
    assert.strictEqual(path.dirname(scratchHome!), h.signInHomes);
    assert.isFalse(yield* fileSystem.exists(path.join(scratchHome!, "auth.json")));

    const launched = parseCodexChatGptAuth(
      yield* fileSystem.readFileString(path.join(h.homePath, "auth.json")),
    );
    assert.strictEqual(launched?.tokens.access_token, "access-token-1");
    assert.strictEqual(launched?.tokens.refresh_token, "");
    assert.strictEqual(h.changed(), 1);
  }).pipe(Effect.scoped, provide),
);

it.live.each([
  [
    "server",
    {
      type: "browser",
      id: "browser",
      url: "https://auth.openai.com/oauth/authorize?state=s",
      requiresConsent: false,
      acceptsCallback: false,
    },
  ],
  [
    "client",
    {
      type: "deviceCode",
      id: "deviceCode",
      url: "https://auth.openai.com/codex/device",
      userCode: "ABCD-1234",
    },
  ],
  [
    undefined,
    {
      type: "deviceCode",
      id: "deviceCode",
      url: "https://auth.openai.com/codex/device",
      userCode: "ABCD-1234",
    },
  ],
] as const)(
  "publishes the %s callback step and cancel stops the Codex login",
  ([callbackMode, interaction]) =>
    Effect.gen(function* () {
      const h = yield* makeHarness("hang");
      const started = yield* h.controller.start(
        "owner",
        undefined,
        undefined,
        undefined,
        callbackMode,
      );
      const waiting = yield* h.phase("waiting");
      assert.deepEqual(waiting.interaction, interaction);
      const pid = yield* h.pid;
      yield* h.controller.cancel("owner", started.flowId!);
      const cancel = (yield* h.requests).find(
        (request) => request.method === "account/login/cancel",
      );
      assert.deepEqual(cancel?.params, {
        loginId: callbackMode === "server" ? "login-browser" : "login-device",
      });
      assert.isFalse(isAlive(pid));
      assert.strictEqual(h.changed(), 0);
    }).pipe(Effect.scoped, provide),
);

it.live("explains how to enable device code sign-in when ChatGPT refuses it", () =>
  Effect.gen(function* () {
    const h = yield* makeHarness("deviceCodeDisabled");
    yield* h.controller.start("owner", undefined, "chatgpt", undefined, "client");
    const failed = yield* h.phase("failed");
    assert.include(failed.message, "Turn on device code sign-in for Codex in ChatGPT security");
  }).pipe(Effect.scoped, provide),
);

it.live("signs in with an API key without exposing it on failure", () =>
  Effect.gen(function* () {
    for (const scenario of ["complete", "rejectApiKey"] as const) {
      const h = yield* makeHarness(scenario);
      const started = yield* h.controller.start("owner", undefined, "apiKey");
      const waiting = yield* h.phase("waiting");
      assert.deepEqual(waiting.interaction, {
        type: "credentials",
        id: "apiKey",
        fields: [{ name: "apiKey", label: "OpenAI API key", secret: true }],
      });
      yield* h.controller.respond!("owner", {
        instanceId,
        flowId: started.flowId!,
        interactionId: "apiKey",
        response: { type: "credentials", values: { apiKey: ` ${apiKey} ` } },
      });
      if (scenario === "complete") {
        yield* h.phase("succeeded");
        assert.strictEqual(h.changed(), 1);
      } else {
        const failed = yield* h.phase("failed");
        assert.strictEqual(failed.message, "Codex did not accept the API key.");
        assert.notInclude(JSON.stringify(failed), apiKey);
      }
      const login = (yield* h.requests).find((request) => request.method === "account/login/start");
      assert.deepEqual(login?.params, { type: "apiKey", apiKey });
    }
  }).pipe(Effect.scoped, provide),
);

it.live("logs out through Codex after stopping sessions", () =>
  Effect.gen(function* () {
    const h = yield* makeHarness("complete");
    let stopped = false;
    const state = yield* h.controller.logout(
      Effect.sync(() => {
        stopped = true;
      }),
    );
    assert.isTrue(stopped);
    assert.strictEqual(state.message, "Signed out of Codex.");
    assert.include(
      (yield* h.requests).map((request) => request.method),
      "account/logout",
    );
    assert.strictEqual(h.changed(), 1);
  }).pipe(Effect.scoped, provide),
);

it.live("reports a missing Codex binary as not installed", () =>
  Effect.gen(function* () {
    const h = yield* makeHarness("complete", { missingBinary: true });
    yield* h.controller.start("owner");
    const failed = yield* h.phase("failed");
    assert.strictEqual(failed.message, "Codex is not installed. Install Codex, then sign in.");
  }).pipe(Effect.scoped, provide),
);
