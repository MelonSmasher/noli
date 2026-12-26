import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import { type ProviderAuthState, ProviderInstanceId } from "@noli/contracts";
import { ProviderCredentialError } from "@noli/provider-core/server/errors";
import type { ProviderCredentials } from "@noli/provider-core/server/ProviderHost";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Stream from "effect/Stream";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import {
  claudeKeychainItem,
  claudeSignInEnvironment,
  claudeSignInScratch,
  claudeSignInUrl,
  claudeSignInUsesLoopbackCallback,
  extractClaudeSignInUrl,
  makeClaudeAuth,
} from "./ClaudeAuth.ts";
import { decodeClaudeCredential } from "./Drivers/ClaudeHome.ts";

const testLayer = Layer.mergeAll(NodeServices.layer, NodeCrypto.layer);
const owner = "session-1";
const PRINTED_URL = "https://claude.ai/oauth/authorize?abc123";
const OPENED_URL =
  "https://claude.com/cai/oauth/authorize?code=true&redirect_uri=http%3A%2F%2Flocalhost%3A40123%2Fcallback&state=s";
const OPENED_CODE_URL =
  "https://claude.ai/oauth/authorize?code=true&redirect_uri=https%3A%2F%2Fconsole.anthropic.com%2Foauth%2Fcode%2Fcallback&state=s";

// Mirrors `claude auth` 2.1.337 over pipes: a link, a prompt, then the code on stdin.
// In "browser" mode it opens $BROWSER and waits for the localhost callback, a FIFO here.
// Like the real CLI on Linux, it saves the sign-in under CLAUDE_SECURESTORAGE_CONFIG_DIR and the
// account under CLAUDE_CONFIG_DIR.
const fakeClaude = (
  dir: string,
  options: {
    readonly openedUrl?: string;
    readonly skipBrowser?: boolean;
    readonly browserFlags?: string;
    readonly printedLine?: string;
  } = {},
) => `#!/bin/sh
dir='${dir}'
case "$1 $2" in
"auth login")
  echo "$3" > "$dir/method"
  echo $$ > "$dir/pid"
  printf '%s\\n%s\\n%s\\n' "$CLAUDE_CONFIG_DIR" "$CLAUDE_SECURESTORAGE_CONFIG_DIR" "$HOME" > "$dir/scratch"
  printf '%s' "$DBUS_SESSION_BUS_ADDRESS" > "$dir/bus"
  echo "Opening browser to sign in…"
  ${options.skipBrowser ? ":" : `if [ -n "$BROWSER" ] && [ "$BROWSER" != true ]; then "$BROWSER" ${options.browserFlags ?? ""} '${options.openedUrl ?? OPENED_URL}'; fi`}
  echo "If the browser didn't open, visit:"
  printf '%s\\n' '${options.printedLine ?? PRINTED_URL}'
  printf 'Paste code here if prompted > '
  if [ -e "$dir/callback" ]; then
    read -r done < "$dir/callback"
  else
    IFS= read -r code || { echo "Input ended before a code was pasted."; exit 1; }
    printf '%s' "$code" > "$dir/received"
    [ "$code" = good-code ] || exit 1
  fi
  printf '%s' '{"claudeAiOauth":{"accessToken":"access-1","refreshToken":"refresh-1","expiresAt":4102444800000,"scopes":["user:inference","user:profile"],"subscriptionType":"max","futureField":1}}' > "$CLAUDE_SECURESTORAGE_CONFIG_DIR/.credentials.json"
  printf '%s' '{"oauthAccount":{"organizationUuid":"11111111-2222-4333-8444-555555555555","accountUuid":"66666666-7777-4888-9999-aaaaaaaaaaaa","emailAddress":"work@example.com","displayName":"Work"}}' > "$CLAUDE_CONFIG_DIR/.claude.json"
  echo "Login successful."
  ;;
"auth status")
  if [ -e "$CLAUDE_SECURESTORAGE_CONFIG_DIR/.credentials.json" ]; then echo '{"loggedIn":true,"authMethod":"claude.ai"}'; exit 0; fi
  echo '{"loggedIn":false,"authMethod":"none"}'; exit 1
  ;;
esac
`;

/** An in-memory vault entry. */
const memoryCredentials = () => {
  let stored: Uint8Array | undefined;
  const credentials: ProviderCredentials = {
    binding: { owner: "noli", key: "account:test:claude" },
    get: Effect.sync(() => Option.fromNullishOr(stored)),
    set: (bytes) =>
      Effect.sync(() => {
        stored = bytes;
      }),
    remove: Effect.sync(() => {
      stored = undefined;
    }),
  };
  return { credentials, current: () => stored };
};

const makeHarness = Effect.fn("ClaudeAuth.test.makeHarness")(function* (
  options: {
    readonly statusSaysSignedOut?: boolean;
    readonly failingVault?: boolean;
    readonly openedUrl?: string;
    readonly skipBrowser?: boolean;
    readonly browserFlags?: string;
    readonly printedLine?: string;
  } = {},
) {
  const fs = yield* FileSystem.FileSystem;
  const dir = yield* fs.makeTempDirectoryScoped({ prefix: "noli-claude-auth-" });
  const sharedHome = `${dir}/shared-home`;
  yield* fs.makeDirectory(sharedHome);
  const binaryPath = `${dir}/claude`;
  const script = fakeClaude(dir, options);
  yield* fs.writeFileString(
    binaryPath,
    options.statusSaysSignedOut
      ? script.replace('if [ -e "$CLAUDE_SECURESTORAGE_CONFIG_DIR/.credentials.json" ]', "if false")
      : script,
    { mode: 0o755 },
  );
  const vault = memoryCredentials();
  let changes = 0;
  const controller = yield* makeClaudeAuth({
    instanceId: ProviderInstanceId.make("account-00000000-0000-4000-8000-000000000001"),
    binaryPath,
    environment: { PATH: "/usr/bin:/bin", HOME: dir, DBUS_SESSION_BUS_ADDRESS: "unix:path=/real" },
    credentials: options.failingVault
      ? {
          ...vault.credentials,
          set: () =>
            Effect.fail(new ProviderCredentialError({ operation: "set", cause: "vault offline" })),
        }
      : vault.credentials,
    sharedHomePath: sharedHome,
    onChanged: Effect.sync(() => {
      changes++;
    }),
  }).pipe(Effect.provideService(HostProcess.Platform, "linux"));
  const waitFor = (predicate: (state: ProviderAuthState) => boolean) =>
    controller
      .subscribe(owner)
      .pipe(Stream.filter(predicate), Stream.runHead, Effect.map(Option.getOrThrow));
  const finished = waitFor(
    (state) =>
      state.phase === "succeeded" || state.phase === "failed" || state.phase === "cancelled",
  );
  const waiting = waitFor((state) => state.phase === "waiting");
  const scratchDirs = fs
    .readFileString(`${dir}/scratch`)
    .pipe(Effect.map((text) => text.trim().split("\n")));
  return {
    fs,
    dir,
    sharedHome,
    controller,
    waiting,
    finished,
    scratchDirs,
    vault: vault.current,
    seedVault: vault.credentials.set,
    changes: () => changes,
  };
});

// The fixtures are /bin/sh scripts.
describe.skipIf(HostProcess.Platform.defaultValue() === "win32")("Claude Code sign-in", () => {
  it.live("moves the sign-in into the vault and leaves no copy in any home", () =>
    Effect.gen(function* () {
      const { fs, dir, sharedHome, controller, waiting, finished, scratchDirs, vault, changes } =
        yield* makeHarness();
      yield* controller.start(owner, Effect.void, "sso", undefined, "client");
      const prompt = yield* waiting;
      assert.deepInclude(prompt.interaction, {
        type: "browser",
        url: PRINTED_URL,
        acceptsCallback: true,
        callbackKind: "code",
      });
      yield* controller.complete(owner, { flowId: prompt.flowId!, callbackUrl: " good-code " });
      assert.strictEqual((yield* finished).phase, "succeeded");
      assert.strictEqual(yield* fs.readFileString(`${dir}/received`), "good-code");
      assert.strictEqual((yield* fs.readFileString(`${dir}/method`)).trim(), "--sso");
      assert.strictEqual(changes(), 1);

      const stored = vault();
      assert.isDefined(stored);
      const record = JSON.parse(new TextDecoder().decode(stored));
      assert.strictEqual(record.format, "claude-code");
      // Claude Code's object is kept whole, fields Noli does not know included.
      assert.deepStrictEqual(record.data.claudeAiOauth, {
        accessToken: "access-1",
        refreshToken: "refresh-1",
        expiresAt: 4102444800000,
        scopes: ["user:inference", "user:profile"],
        subscriptionType: "max",
        futureField: 1,
      });
      assert.deepStrictEqual(decodeClaudeCredential(stored!)?.account, {
        organizationUuid: "11111111-2222-4333-8444-555555555555",
        accountUuid: "66666666-7777-4888-9999-aaaaaaaaaaaa",
        emailAddress: "work@example.com",
      });

      // The CLI ran in its own scratch home on a dead bus, and that home is gone.
      const [configDir, storageDir, home] = yield* scratchDirs;
      assert.notStrictEqual(configDir, sharedHome);
      assert.notStrictEqual(home, dir);
      assert.match(yield* fs.readFileString(`${dir}/bus`), /^unix:path=.*dead-bus$/);
      for (const scratch of [configDir!, storageDir!, home!]) {
        assert.isFalse(yield* fs.exists(scratch));
      }
      assert.isFalse(yield* fs.exists(`${sharedHome}/.credentials.json`));
    }).pipe(Effect.scoped, Effect.provide(testLayer)),
  );

  it.live("finishes through the localhost callback when the browser runs on this machine", () =>
    Effect.gen(function* () {
      const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
      const { fs, dir, controller, waiting, finished } = yield* makeHarness();
      yield* spawner.exitCode(ChildProcess.make("mkfifo", [`${dir}/callback`]));
      yield* controller.start(owner, Effect.void, undefined, undefined, "server");
      const prompt = yield* waiting;
      assert.deepInclude(prompt.interaction, { url: OPENED_URL, acceptsCallback: false });
      // The browser follows the link and claude.ai redirects to the CLI's own listener.
      yield* fs.writeFileString(`${dir}/callback`, "done\n");
      assert.strictEqual((yield* finished).phase, "succeeded");
      assert.strictEqual((yield* fs.readFileString(`${dir}/method`)).trim(), "--claudeai");
    }).pipe(Effect.scoped, Effect.provide(testLayer)),
  );

  it.live.each([
    {
      label: "opened URL uses a code callback (with $BROWSER flags)",
      options: { openedUrl: OPENED_CODE_URL, browserFlags: "--new-tab" },
      expectedUrl: OPENED_CODE_URL,
    },
    {
      label: "CLI skips $BROWSER and prints an ANSI-wrapped link",
      options: { skipBrowser: true, printedLine: `\u001b[36mVisit: ${PRINTED_URL}\u001b[0m` },
      expectedUrl: PRINTED_URL,
    },
  ])("accepts a pasted auth code in server mode when $label", ({ options, expectedUrl }) =>
    Effect.gen(function* () {
      const { fs, dir, controller, waiting, finished } = yield* makeHarness(options);
      yield* controller.start(owner, Effect.void, undefined, undefined, "server");
      const prompt = yield* waiting;
      assert.deepInclude(prompt.interaction, {
        type: "browser",
        url: expectedUrl,
        acceptsCallback: true,
        callbackKind: "code",
      });
      yield* controller.complete(owner, { flowId: prompt.flowId!, callbackUrl: "good-code" });
      assert.strictEqual((yield* finished).phase, "succeeded");
      assert.strictEqual(yield* fs.readFileString(`${dir}/received`), "good-code");
    }).pipe(Effect.scoped, Effect.provide(testLayer)),
  );

  it.live("fails without echoing a rejected code", () =>
    Effect.gen(function* () {
      const { fs, controller, waiting, finished, scratchDirs, vault, changes } =
        yield* makeHarness();
      yield* controller.start(owner, Effect.void, "claudeai", undefined, "client");
      const prompt = yield* waiting;
      const malformed = yield* Effect.flip(
        controller.complete(owner, { flowId: prompt.flowId!, callbackUrl: "secret code-123" }),
      );
      assert.notInclude(malformed.detail, "secret");
      yield* controller.complete(owner, { flowId: prompt.flowId!, callbackUrl: "secret-code-123" });
      const done = yield* finished;
      assert.strictEqual(done.phase, "failed");
      assert.notInclude(JSON.stringify(done), "secret-code-123");
      // Nothing reached the vault, so there is nothing to re-probe.
      assert.isUndefined(vault());
      assert.strictEqual(changes(), 0);
      const [configDir] = yield* scratchDirs;
      assert.isFalse(yield* fs.exists(configDir!));
    }).pipe(Effect.scoped, Effect.provide(testLayer)),
  );

  it.live("fails when the CLI exits 0 but auth status is signed out", () =>
    Effect.gen(function* () {
      const { controller, waiting, finished, vault } = yield* makeHarness({
        statusSaysSignedOut: true,
      });
      yield* controller.start(owner, Effect.void, "claudeai", undefined, "client");
      const prompt = yield* waiting;
      yield* controller.complete(owner, { flowId: prompt.flowId!, callbackUrl: "good-code" });
      const done = yield* finished;
      assert.strictEqual(done.phase, "failed");
      assert.include(done.message, "did not report a signed-in account");
      assert.isUndefined(vault());
    }).pipe(Effect.scoped, Effect.provide(testLayer)),
  );

  it.live("fails, keeping no copy, when the vault cannot store the sign-in", () =>
    Effect.gen(function* () {
      const { fs, controller, waiting, finished, scratchDirs } = yield* makeHarness({
        failingVault: true,
      });
      yield* controller.start(owner, Effect.void, "claudeai", undefined, "client");
      const prompt = yield* waiting;
      yield* controller.complete(owner, { flowId: prompt.flowId!, callbackUrl: "good-code" });
      assert.strictEqual((yield* finished).phase, "failed");
      const [, storageDir] = yield* scratchDirs;
      assert.isFalse(yield* fs.exists(storageDir!));
    }).pipe(Effect.scoped, Effect.provide(testLayer)),
  );

  it.live("cancel stops the CLI and removes its scratch home", () =>
    Effect.gen(function* () {
      const { fs, dir, controller, waiting, scratchDirs } = yield* makeHarness();
      yield* controller.start(owner, Effect.void, "claudeai", undefined, "client");
      const prompt = yield* waiting;
      const pid = Number((yield* fs.readFileString(`${dir}/pid`)).trim());
      assert.strictEqual((yield* controller.cancel(owner, prompt.flowId!)).phase, "cancelled");
      assert.throws(() => process.kill(pid, 0));
      const [configDir] = yield* scratchDirs;
      assert.isFalse(yield* fs.exists(configDir!));
    }).pipe(Effect.scoped, Effect.provide(testLayer)),
  );

  it.live("logout removes the vault's sign-in and any shared-home leftover", () =>
    Effect.gen(function* () {
      const { fs, sharedHome, controller, seedVault, vault, changes } = yield* makeHarness();
      yield* seedVault(new TextEncoder().encode("{}"));
      yield* fs.writeFileString(`${sharedHome}/.credentials.json`, "{}");
      const state = yield* controller.logout(Effect.void);
      assert.strictEqual(state.message, "Signed out of Claude Code.");
      assert.isUndefined(vault());
      assert.isFalse(yield* fs.exists(`${sharedHome}/.credentials.json`));
      assert.strictEqual(changes(), 1);
    }).pipe(Effect.scoped, Effect.provide(testLayer)),
  );

  it.effect("signs in on macOS with the real HOME, naming the Keychain item Noli deletes", () =>
    Effect.gen(function* () {
      const path = yield* Path.Path;
      const scratch = claudeSignInScratch(path, "/tmp/noli-claude-login-x");
      const darwin = claudeSignInEnvironment({
        base: { HOME: "/Users/me", USER: "me" },
        scratch,
        platform: "darwin",
        path,
      });
      assert.deepStrictEqual(darwin, {
        HOME: "/Users/me",
        USER: "me",
        CLAUDE_CONFIG_DIR: scratch.configDir,
        CLAUDE_SECURESTORAGE_CONFIG_DIR: scratch.storageDir,
      });
      const item = yield* claudeKeychainItem(scratch.storageDir, "me");
      // The first 8 hex digits of sha256("/tmp/noli-claude-login-x/storage").
      const service = "Claude Code-credentials-47856c39";
      assert.deepStrictEqual(item.read, ["find-generic-password", "-a", "me", "-w", "-s", service]);
      assert.deepStrictEqual(item.remove, ["delete-generic-password", "-a", "me", "-s", service]);
    }).pipe(Effect.provide(testLayer)),
  );

  it("accepts only Anthropic sign-in links", () => {
    assert.strictEqual(claudeSignInUrl(PRINTED_URL), PRINTED_URL);
    assert.strictEqual(claudeSignInUrl(OPENED_URL), OPENED_URL);
    for (const url of [
      "http://claude.ai/oauth/authorize",
      "https://claude.ai.evil.test/oauth",
      "https://user:pass@claude.ai/oauth",
      "javascript:alert(1)",
    ]) {
      assert.isUndefined(claudeSignInUrl(url));
    }
  });

  it("detects whether a Claude sign-in URL uses a loopback callback or a code page", () => {
    const withRedirect = (uri: string) =>
      `https://claude.ai/oauth/authorize?redirect_uri=${encodeURIComponent(uri)}`;
    assert.isTrue(claudeSignInUsesLoopbackCallback(OPENED_URL));
    for (const uri of [
      "http://127.0.0.1:54321/cb",
      "http://[::1]:54321/cb",
      "http://localhost.:54321/cb",
    ]) {
      assert.isTrue(claudeSignInUsesLoopbackCallback(withRedirect(uri)));
    }
    for (const uri of [
      "https://console.anthropic.com/oauth/code/callback",
      "https://platform.claude.com/oauth/code/callback",
      "https://localhost:40123/callback",
      "http://localhost:0/callback",
      "http://user:pass@localhost:40123/callback",
      "http://localhost.evil.test:40123/callback",
    ]) {
      assert.isFalse(claudeSignInUsesLoopbackCallback(withRedirect(uri)));
    }
    assert.isFalse(claudeSignInUsesLoopbackCallback(PRINTED_URL));
    assert.strictEqual(
      extractClaudeSignInUrl(`\u001b[4mOpen (${PRINTED_URL}).\u001b[0m`),
      PRINTED_URL,
    );
  });
});
