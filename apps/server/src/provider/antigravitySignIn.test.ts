import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import { ProviderInstanceId } from "@noli/contracts";
import type { ProviderCredentials } from "@noli/provider-core/server/ProviderHost";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as TestClock from "effect/testing/TestClock";

import { antigravityCliEnvironment } from "./antigravityAuthSupport.ts";
import {
  type AntigravitySignInTiming,
  antigravityHomeTokenPath,
  readAntigravityToken,
  startAntigravityCodeLogin,
} from "./antigravitySignIn.ts";

// A stand-in for the official client, as Noli's worker tests used: sign-in and quota only.
const LOGIN_URL =
  "https://accounts.google.com/o/oauth2/auth?client_id=fixture-client&code_challenge=fixture-challenge" +
  "&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=fixture-state";
const VERIFY_URL =
  "https://accounts.google.com/v3/signin/continue?plt=fixture-plt&continue=https://developers.google.com/done";
const TOKEN = {
  token: {
    access_token: "access-1",
    token_type: "Bearer",
    refresh_token: "refresh-1",
    expiry: "2099-01-01T00:00:00Z",
    expires_in: 3599,
  },
  auth_method: "consumer",
  id_token_email: "user@example.com",
};
const USAGE = {
  status: "SUCCESS",
  command: { name: "usage", data: { groups: [] } },
};

const shellQuote = (value: string) => `'${value.replaceAll("'", `'\\''`)}'`;

const FAKE_CLIENT = [
  "#!/bin/sh",
  'data="$HOME/.gemini/antigravity-cli"',
  'token="$data/antigravity-oauth-token"',
  'case "$1 $2" in',
  '  "login --no-browser")',
  "    echo 'diagnostic https://accounts.google.com/o/oauth2/auth?client_id=stderr token=secret' >&2",
  "    echo 'See https://evil.example/o/oauth2/auth?client_id=a first.'",
  "    echo 'Open this URL in a browser to sign in with Google:'",
  `    printf '\\n  %s\\n\\n' ${shellQuote(LOGIN_URL)}`,
  "    printf 'Paste the authorization code (or full callback URL) and press Enter: '",
  '    IFS= read -r code || code=""',
  '    printf \'%s\\n\' "$code" >> "$HOME/.fixture-codes"',
  "    if [ \"$code\" != good-code ]; then echo 'Error: login cancelled' >&2; exit 1; fi",
  '    mkdir -p "$data"',
  `    printf '%s' ${shellQuote(JSON.stringify(TOKEN))} > "$token"`,
  "    echo 'Signed in as user@example.com'",
  "    ;;",
  '  "usage --json")',
  "    if [ ! -f \"$token\" ]; then echo 'Error: Please sign in to view account usage.' >&2; exit 1; fi",
  '    count=$(( $(cat "$HOME/.fixture-usage" 2>/dev/null || echo 0) + 1 ))',
  '    echo "$count" > "$HOME/.fixture-usage"',
  '    if [ "$FIXTURE_MODE" = verify ] && [ "$count" -le 2 ]; then',
  "      echo 'Error: Eligibility check failed: Your current account is not eligible for Antigravity.' >&2",
  `      printf '\\nPlease verify your account in your browser to continue:\\n%s\\n' ${shellQuote(VERIFY_URL)} >&2`,
  "      exit 1",
  "    fi",
  `    printf '%s' ${shellQuote(JSON.stringify(USAGE))}`,
  "    ;;",
  "  *) exit 2 ;;",
  "esac",
  "",
].join("\n");

const signInWith = Effect.fn("signInWith")(function* (
  options: { readonly mode?: string; readonly timing?: Partial<AntigravitySignInTiming> } = {},
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const root = yield* fs.makeTempDirectoryScoped({ prefix: "noli-agy-sign-in-" });
  const executablePath = path.join(root, "antigravity");
  yield* fs.writeFileString(executablePath, FAKE_CLIENT);
  yield* fs.chmod(executablePath, 0o755);
  const home = path.join(root, "profile", "home");
  const launchTokenPath = path.join(root, "profile", "antigravity-acp", "antigravity-oauth-token");
  let stored: Uint8Array | undefined;
  const vault: ProviderCredentials = {
    binding: { owner: "noli", key: "account:fixture:antigravity" },
    get: Effect.sync(() => Option.fromUndefinedOr(stored)),
    set: (credentials) =>
      Effect.sync(() => {
        stored = credentials;
      }),
    remove: Effect.sync(() => {
      stored = undefined;
    }),
  };
  const shown = yield* Deferred.make<string>();
  const authorizationUrls: Array<string> = [];
  const verificationUrls: Array<string> = [];
  const login = yield* startAntigravityCodeLogin({
    instanceId: ProviderInstanceId.make("antigravity"),
    executablePath,
    home,
    environment: antigravityCliEnvironment(
      path,
      { PATH: "/usr/bin:/bin", FIXTURE_MODE: options.mode ?? "" },
      home,
      undefined,
    ),
    launchTokenPath,
    vault,
    onAuthorizationUrl: (url) =>
      Effect.sync(() => authorizationUrls.push(url)).pipe(
        Effect.andThen(Deferred.succeed(shown, url)),
        Effect.asVoid,
      ),
    onVerificationUrl: (url) =>
      Effect.sync(() => {
        verificationUrls.push(url);
      }),
    ...(options.timing ? { timing: options.timing } : {}),
  });
  const readFile = (file: string) => fs.readFileString(file).pipe(Effect.orElseSucceed(() => ""));
  return {
    login,
    shown,
    authorizationUrls,
    verificationUrls,
    vault: () => (stored === undefined ? undefined : new TextDecoder().decode(stored)),
    launchTokenPath,
    homeTokenPath: antigravityHomeTokenPath(path, home),
    codes: readFile(path.join(home, ".fixture-codes")),
    usageReads: readFile(path.join(home, ".fixture-usage")),
    readFile,
  };
});

describe("Antigravity sign-in", () => {
  it.live("shows only the Google link and completes the sign-in with the pasted code", () =>
    Effect.gen(function* () {
      if (yield* HostProcess.isWindows) return;
      const f = yield* signInWith();
      const completed = yield* Effect.forkScoped(f.login.completed);
      expect(yield* Deferred.await(f.shown)).toBe(LOGIN_URL);
      yield* f.login.submit("good-code");
      yield* Fiber.join(completed);

      expect(f.authorizationUrls).toEqual([LOGIN_URL]);
      expect(f.verificationUrls).toEqual([]);
      expect(yield* f.codes).toBe("good-code\n");
      // The account check ran once, in the account's own home.
      expect(yield* f.usageReads).toBe("1\n");
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );

  it.live("shows Google's verification link once and repeats the account check", () =>
    Effect.gen(function* () {
      if (yield* HostProcess.isWindows) return;
      const f = yield* signInWith({ mode: "verify", timing: { retryMs: 10 } });
      const completed = yield* Effect.forkScoped(f.login.completed);
      yield* Deferred.await(f.shown);
      yield* f.login.submit("good-code");
      yield* Fiber.join(completed);

      expect(f.verificationUrls).toEqual([VERIFY_URL]);
      expect(yield* f.usageReads).toBe("3\n");
      expect(f.vault()).toBeDefined();
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );

  it.effect("closes the code prompt after five minutes and keeps nothing", () =>
    Effect.gen(function* () {
      if (yield* HostProcess.isWindows) return;
      const f = yield* signInWith();
      const completed = yield* Effect.forkScoped(f.login.completed);
      yield* Deferred.await(f.shown);
      yield* TestClock.adjust("5 minutes");
      const exit = yield* Fiber.await(completed);

      expect(Exit.isFailure(exit)).toBe(true);
      if (Exit.isFailure(exit)) {
        expect(JSON.stringify(exit.cause)).toContain("Google sign-in expired");
      }
      expect(f.vault()).toBeUndefined();
      expect(yield* f.readFile(f.launchTokenPath)).toBe("");
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );

  it.live("exports the client's token file to the vault, and nothing for a rejected code", () =>
    Effect.gen(function* () {
      if (yield* HostProcess.isWindows) return;
      const rejected = yield* signInWith();
      const failing = yield* Effect.forkScoped(rejected.login.completed);
      yield* Deferred.await(rejected.shown);
      yield* rejected.login.submit("bad-code");
      expect(Exit.isFailure(yield* Fiber.await(failing))).toBe(true);
      expect(rejected.vault()).toBeUndefined();
      expect(yield* rejected.readFile(rejected.launchTokenPath)).toBe("");

      const f = yield* signInWith();
      const completed = yield* Effect.forkScoped(f.login.completed);
      yield* Deferred.await(f.shown);
      yield* f.login.submit("good-code");
      yield* Fiber.join(completed);

      expect(JSON.parse(f.vault() ?? "null")).toEqual({ format: "antigravity", data: TOKEN });
      // Sessions launch without the refresh token, and the client's own copy is gone.
      const { refresh_token: _refreshToken, ...accessOnly } = TOKEN.token;
      const launchToken = yield* f.readFile(f.launchTokenPath);
      expect(launchToken).not.toContain("refresh_token");
      expect(JSON.parse(launchToken)).toEqual({ ...TOKEN, token: accessOnly });
      expect(yield* f.readFile(f.homeTokenPath)).toBe("");
      expect((yield* readAntigravityToken(f.launchTokenPath))?.email).toBe("user@example.com");
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );
});
