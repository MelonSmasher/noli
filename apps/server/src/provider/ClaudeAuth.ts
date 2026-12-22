import {
  type ProviderAuthMethod,
  type ProviderInstanceId,
  ProviderSetupError,
} from "@noli/contracts";
import type { ProviderAuthController } from "@noli/provider-core/server/auth";
import { collectUint8StreamText } from "@noli/provider-core/server/collectStreamText";
import type { ProviderCredentials } from "@noli/provider-core/server/ProviderHost";
import * as ProviderAuthFlow from "@noli/provider-core/server/providerAuthFlow";
import * as HostProcess from "@noli/shared/HostProcess";
import { resolveSpawnCommand } from "@noli/shared/shell";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Queue from "effect/Queue";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";
import * as NodeOS from "node:os";

import {
  type ClaudeAccount,
  claudeCredentialFromOauth,
  encodeClaudeCredential,
  removeSharedClaudeCredentials,
} from "./Drivers/ClaudeHome.ts";

/**
 * Sign-in runs the unmodified `claude auth login` in a scratch home made for that one sign-in and
 * only passes the one-time code from claude.ai to its stdin. Once `claude auth status` confirms
 * it, Noli moves the sign-in Claude saved into the account's vault entry and removes every copy
 * Claude kept, so sessions get only its access token.
 */
const CLAUDE_AUTH_METHODS: ReadonlyArray<ProviderAuthMethod> = [
  {
    id: "claudeai",
    name: "Claude subscription",
    description: "Use a Claude Pro, Max, Team, or Enterprise plan.",
    type: "agent",
  },
  {
    id: "sso",
    name: "Single sign-on",
    description: "Use your organization's SSO.",
    type: "agent",
  },
];

const STATUS_TIMEOUT = "30 seconds";
const OPENED_URL_FALLBACK_GRACE = "1 second";
const MAX_URL_LENGTH = 16_384;
const MAX_CODE_LENGTH = 4_096;
const MAX_CREDENTIAL_BYTES = 64 * 1024;
const SIGN_IN_HOSTS = /(?:^|\.)(?:claude\.ai|claude\.com|anthropic\.com)$/u;
// Strips CSI and OSC terminal escape sequences before scanning printed CLI output for sign-in links.
const ANSI_ESCAPE = /\u001b(?:\][^\u0007\u001b]*(?:\u0007|\u001b\\)|\[[0-9;?]*[ -/]*[@-~])/gu;
const HTTPS_TOKEN = /https:\/\/\S+/gu;
const TRAILING_URL_PUNCTUATION = /[.,;:!?)>\]"']+$/u;

const AuthStatus = Schema.fromJsonString(Schema.Struct({ loggedIn: Schema.Boolean }));
const decodeAuthStatus = Schema.decodeUnknownOption(AuthStatus);
const NativeCredentials = Schema.fromJsonString(
  Schema.Struct({ claudeAiOauth: Schema.optional(Schema.Unknown) }),
);
const decodeNativeCredentials = Schema.decodeUnknownOption(NativeCredentials);
const AccountConfig = Schema.fromJsonString(
  Schema.Struct({
    oauthAccount: Schema.optional(
      Schema.Struct({
        organizationUuid: Schema.optional(Schema.Unknown),
        accountUuid: Schema.optional(Schema.Unknown),
        emailAddress: Schema.optional(Schema.Unknown),
      }),
    ),
  }),
);
const decodeAccountConfig = Schema.decodeUnknownOption(AccountConfig);

/** A sign-in page link the CLI printed or opened; anything else is ignored. */
export function claudeSignInUrl(value: string): string | undefined {
  const text = value.trim();
  if (text.length > MAX_URL_LENGTH || /\s/u.test(text)) return undefined;
  const url = URL.parse(text);
  return url?.protocol === "https:" &&
    url.username === "" &&
    url.password === "" &&
    SIGN_IN_HOSTS.test(url.hostname)
    ? text
    : undefined;
}

/** Extracts the first valid Claude sign-in URL from CLI output (stripping ANSI escapes). */
export function extractClaudeSignInUrl(text: string): string | undefined {
  for (const match of text.replace(ANSI_ESCAPE, "").matchAll(HTTPS_TOKEN)) {
    const valid = claudeSignInUrl(match[0].replace(TRAILING_URL_PUNCTUATION, ""));
    if (valid !== undefined) return valid;
  }
  return undefined;
}

const LOOPBACK_HOSTS = new Set(["localhost", "127.0.0.1", "[::1]", "::1"]);

/** True when the sign-in URL redirects back to a local listener instead of showing a code to paste. */
export function claudeSignInUsesLoopbackCallback(value: string): boolean {
  const redirect = URL.parse(value)?.searchParams.get("redirect_uri");
  const parsed = redirect ? URL.parse(redirect) : null;
  return (
    parsed !== null &&
    parsed.protocol === "http:" &&
    parsed.username === "" &&
    parsed.password === "" &&
    parsed.port !== "0" &&
    LOOPBACK_HOSTS.has(parsed.hostname.toLowerCase().replace(/\.$/u, ""))
  );
}

function quoteShellArgument(value: string): string {
  return `'${value.replaceAll("'", `'"'"'`)}'`;
}

/** The directories of one sign-in's scratch home, all inside `root`. */
export interface ClaudeSignInScratch {
  readonly root: string;
  readonly home: string;
  readonly configDir: string;
  readonly storageDir: string;
  readonly runtimeDir: string;
  readonly tmpDir: string;
}

export const claudeSignInScratch = (path: Path.Path, root: string): ClaudeSignInScratch => ({
  root,
  home: path.join(root, "home"),
  configDir: path.join(root, "config"),
  storageDir: path.join(root, "storage"),
  runtimeDir: path.join(root, "run"),
  tmpDir: path.join(root, "tmp"),
});

/**
 * The sign-in's environment. On macOS Claude keeps the sign-in in the Keychain, which needs the
 * real HOME; everywhere else it gets a private HOME, XDG dirs and a D-Bus address with no socket
 * behind it, because an unset address falls back to the owner's real session bus.
 */
export const claudeSignInEnvironment = (input: {
  readonly base: NodeJS.ProcessEnv;
  readonly scratch: ClaudeSignInScratch;
  readonly platform: NodeJS.Platform;
  readonly path: Path.Path;
}): NodeJS.ProcessEnv => {
  const { scratch, path } = input;
  const environment: NodeJS.ProcessEnv = {
    ...input.base,
    CLAUDE_CONFIG_DIR: scratch.configDir,
    CLAUDE_SECURESTORAGE_CONFIG_DIR: scratch.storageDir,
  };
  if (input.platform === "darwin" || input.platform === "win32") return environment;
  for (const key of Object.keys(environment)) {
    if (key.startsWith("DBUS_")) delete environment[key];
  }
  return {
    ...environment,
    HOME: scratch.home,
    TMPDIR: scratch.tmpDir,
    XDG_CONFIG_HOME: path.join(scratch.home, ".config"),
    XDG_CACHE_HOME: path.join(scratch.home, ".cache"),
    XDG_DATA_HOME: path.join(scratch.home, ".local", "share"),
    XDG_STATE_HOME: path.join(scratch.home, ".local", "state"),
    XDG_RUNTIME_DIR: scratch.runtimeDir,
    DBUS_SESSION_BUS_ADDRESS: `unix:path=${path.join(scratch.runtimeDir, "dead-bus")}`,
  };
};

/**
 * The Keychain item Claude Code names after its secure-storage directory, as Noli reads it
 * (`claude.mjs` `credentials()`): the first 8 hex digits of the path's SHA-256.
 */
export const claudeKeychainItem = Effect.fn("claudeKeychainItem")(function* (
  storageDir: string,
  account: string,
) {
  const digest = yield* Effect.promise(() =>
    crypto.subtle.digest("SHA-256", new TextEncoder().encode(storageDir.normalize("NFC"))),
  );
  const suffix = Buffer.from(digest).toString("hex").slice(0, 8);
  const service = `Claude Code-credentials-${suffix}`;
  return {
    read: ["find-generic-password", "-a", account, "-w", "-s", service],
    remove: ["delete-generic-password", "-a", account, "-s", service],
  } as const;
});

const sanitizedAccount = (config: string): ClaudeAccount | undefined => {
  const parsed = decodeAccountConfig(config);
  const account = Option.isSome(parsed) ? parsed.value.oauthAccount : undefined;
  const text = (value: unknown) =>
    typeof value === "string" && value.trim().length > 0 ? value.trim() : undefined;
  const organizationUuid = text(account?.organizationUuid);
  const accountUuid = text(account?.accountUuid);
  const emailAddress = text(account?.emailAddress);
  return organizationUuid === undefined && accountUuid === undefined && emailAddress === undefined
    ? undefined
    : {
        ...(organizationUuid === undefined ? {} : { organizationUuid }),
        ...(accountUuid === undefined ? {} : { accountUuid }),
        ...(emailAddress === undefined ? {} : { emailAddress }),
      };
};

/** The account Claude Code recorded in a scratch home's `.claude.json`, if it wrote one. */
export const readClaudeScratchAccount = Effect.fn("readClaudeScratchAccount")(function* (
  scratch: ClaudeSignInScratch,
) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  return yield* fileSystem.readFileString(path.join(scratch.configDir, ".claude.json")).pipe(
    Effect.map(sanitizedAccount),
    Effect.orElseSucceed(() => undefined),
  );
});

/** Runs a short command to the end and returns its exit code and stdout. */
const runToEnd = Effect.fnUntraced(function* <E, R>(
  child: Effect.Effect<ChildProcessSpawner.ChildProcessHandle, E, R>,
) {
  return yield* Effect.gen(function* () {
    const handle = yield* child;
    const [stdout, , exitCode] = yield* Effect.all(
      [
        collectUint8StreamText({ stream: handle.stdout, maxBytes: MAX_CREDENTIAL_BYTES }),
        Stream.runDrain(handle.stderr),
        handle.exitCode,
      ],
      { concurrency: "unbounded" },
    );
    return { exitCode: Number(exitCode), stdout: stdout.text };
  }).pipe(Effect.scoped, Effect.timeoutOption(STATUS_TIMEOUT), Effect.map(Option.getOrUndefined));
});

const runSecurity = Effect.fnUntraced(function* (
  args: ReadonlyArray<string>,
  env: NodeJS.ProcessEnv,
) {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  return yield* runToEnd(
    spawner.spawn(ChildProcess.make("/usr/bin/security", args, { env, extendEnv: false })),
  ).pipe(Effect.orElseSucceed(() => undefined));
});

const keychainAccount = (env: NodeJS.ProcessEnv) => env.USER || NodeOS.userInfo().username;

/** Creates a scratch home's directories, owner-only. */
export const prepareClaudeScratch = Effect.fn("prepareClaudeScratch")(function* (root: string) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const scratch = claudeSignInScratch(path, root);
  yield* Effect.forEach(
    [
      scratch.root,
      scratch.home,
      scratch.configDir,
      scratch.storageDir,
      scratch.runtimeDir,
      scratch.tmpDir,
      path.join(scratch.home, ".config"),
      path.join(scratch.home, ".cache"),
      path.join(scratch.home, ".local", "share"),
      path.join(scratch.home, ".local", "state"),
    ],
    (dir) => fileSystem.makeDirectory(dir, { recursive: true, mode: 0o700 }),
    { discard: true },
  );
  return scratch;
});

/** What Claude saved in a scratch home: the macOS Keychain item, else its credentials file. */
export const readClaudeSavedOauth = Effect.fn("readClaudeSavedOauth")(function* (
  scratch: ClaudeSignInScratch,
  env: NodeJS.ProcessEnv,
) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  if ((yield* HostProcess.Platform) === "darwin") {
    const item = yield* claudeKeychainItem(scratch.storageDir, keychainAccount(env));
    const result = yield* runSecurity(item.read, env);
    if (result?.exitCode === 0) {
      const parsed = decodeNativeCredentials(result.stdout.trim());
      if (Option.isSome(parsed)) return parsed.value.claudeAiOauth;
    }
  }
  for (const directory of [scratch.storageDir, scratch.configDir]) {
    const text = yield* fileSystem
      .readFileString(path.join(directory, ".credentials.json"))
      .pipe(Effect.orElseSucceed(() => undefined));
    const parsed = text === undefined ? Option.none() : decodeNativeCredentials(text);
    if (Option.isSome(parsed) && parsed.value.claudeAiOauth !== undefined) {
      return parsed.value.claudeAiOauth;
    }
  }
  return undefined;
});

/** The Keychain item outlives the scratch folder, so it is removed on its own (macOS only). */
export const removeClaudeKeychainItem = Effect.fn("removeClaudeKeychainItem")(function* (
  scratch: ClaudeSignInScratch,
  env: NodeJS.ProcessEnv,
) {
  if ((yield* HostProcess.Platform) !== "darwin") return;
  const item = yield* claudeKeychainItem(scratch.storageDir, keychainAccount(env));
  yield* runSecurity(item.remove, env);
});

export const makeClaudeAuth = Effect.fn("ClaudeAuth.make")(function* (options: {
  readonly instanceId: ProviderInstanceId;
  readonly binaryPath: string;
  /** The instance's Claude environment; each sign-in points it at its own scratch home. */
  readonly environment: NodeJS.ProcessEnv;
  /** The account's vault entry; the only place its sign-in is kept. */
  readonly credentials: ProviderCredentials;
  /** The home every Claude session shares, which must never hold a sign-in. */
  readonly sharedHomePath: string;
  /** Re-probes the provider after its sign-in changed. */
  readonly onChanged: Effect.Effect<void>;
}) {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const platform = yield* HostProcess.Platform;
  const failure = (operation: string, detail: string, cause?: unknown) =>
    new ProviderSetupError({
      instanceId: options.instanceId,
      operation,
      detail,
      ...(cause === undefined ? {} : { cause }),
    });

  const spawnClaude = Effect.fnUntraced(function* (
    args: ReadonlyArray<string>,
    env: NodeJS.ProcessEnv,
    cwd: string,
  ) {
    const command = yield* resolveSpawnCommand(options.binaryPath, args, { env });
    return yield* spawner.spawn(
      ChildProcess.make(command.command, command.args, {
        env,
        extendEnv: false,
        shell: command.shell,
        cwd,
        // Closing the scope (cancel, timeout, shutdown) stops the CLI's whole process group.
        forceKillAfter: "3 seconds",
      }),
    );
  });

  const isSignedIn = (env: NodeJS.ProcessEnv, cwd: string) =>
    runToEnd(spawnClaude(["auth", "status", "--json"], env, cwd)).pipe(
      Effect.map(
        (result) =>
          result !== undefined &&
          result.exitCode === 0 &&
          Option.exists(decodeAuthStatus(result.stdout), (status) => status.loggedIn),
      ),
      Effect.orElseSucceed(() => false),
    );
  const withServices = <A, E>(
    effect: Effect.Effect<
      A,
      E,
      ChildProcessSpawner.ChildProcessSpawner | FileSystem.FileSystem | Path.Path
    >,
  ) =>
    effect.pipe(
      Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
      Effect.provideService(FileSystem.FileSystem, fileSystem),
      Effect.provideService(Path.Path, path),
      Effect.provideService(HostProcess.Platform, platform),
    );

  const authenticate = Effect.fn("ClaudeAuth.authenticate")(function* (
    methodId: string,
    context: ProviderAuthFlow.ProviderAuthFlowContext,
  ) {
    // "server": the client's browser runs on this machine, so the CLI's localhost callback works.
    // Anything else gets claude.ai's code page, and the client pastes the code back.
    const sameMachine = context.callbackMode === "server";
    // A helper stands in for the browser and records the link the CLI wanted to open, so no
    // browser ever opens on this machine. Windows has no portable helper, so it always gets the
    // pasted-code flow; a CLI that ignores BROWSER=true there opens the browser as it did before.
    const capturesBrowser = platform !== "win32";
    const prepareFailure = (cause: unknown) =>
      failure("start", "Could not prepare Claude Code sign-in.", cause);
    // Removed with everything in it when the flow ends, however it ends.
    const directory = yield* fileSystem
      .makeTempDirectoryScoped({ prefix: "noli-claude-login-" })
      .pipe(Effect.mapError(prepareFailure));
    const scratch = yield* withServices(prepareClaudeScratch(directory)).pipe(
      Effect.mapError(prepareFailure),
    );
    const env = claudeSignInEnvironment({
      base: options.environment,
      scratch,
      platform,
      path,
    });
    // The Keychain item outlives the scratch folder, so it goes whatever the outcome.
    yield* Effect.addFinalizer(() => withServices(removeClaudeKeychainItem(scratch, env)));
    const capturedPath = path.join(directory, "url");
    const openedUrl = yield* Deferred.make<string>();
    const readCaptured = fileSystem.readFileString(capturedPath).pipe(
      Effect.map((text) =>
        text
          .split(/\r?\n/u)
          .map(claudeSignInUrl)
          .find((u) => u !== undefined),
      ),
      Effect.orElseSucceed(() => undefined),
      Effect.flatMap((url) =>
        url === undefined ? Effect.void : Deferred.succeed(openedUrl, url).pipe(Effect.asVoid),
      ),
    );
    // Cleared when the folder watch fails, so the flow uses the link the CLI prints.
    let capturing = capturesBrowser;
    if (capturesBrowser) {
      const helper = path.join(directory, "browser");
      const partial = path.join(directory, "url.partial");
      yield* fileSystem
        .writeFileString(
          helper,
          `#!/bin/sh\nprintf '%s\\n' "$@" > ${quoteShellArgument(partial)} && mv ${quoteShellArgument(partial)} ${quoteShellArgument(capturedPath)}\n`,
          { mode: 0o700 },
        )
        .pipe(Effect.mapError(prepareFailure));
      env.BROWSER = helper;
      const watching = yield* Deferred.make<void>();
      const markWatching = () => Deferred.doneUnsafe(watching, Exit.void);
      yield* fileSystem.watch(directory, { onReady: markWatching }).pipe(
        Stream.runForEach(() => readCaptured),
        Effect.catch(() =>
          Effect.sync(() => {
            capturing = false;
          }),
        ),
        Effect.ensuring(Effect.sync(markWatching)),
        Effect.forkScoped,
      );
      yield* Deferred.await(watching);
    } else {
      // The CLI reads BROWSER=true as "no browser" and only prints its link.
      env.BROWSER = "true";
    }

    const child = yield* spawnClaude(["auth", "login", `--${methodId}`], env, directory).pipe(
      Effect.mapError((cause) => failure("start", "Could not start Claude Code sign-in.", cause)),
    );
    const exited = yield* child.exitCode.pipe(
      Effect.map(Number),
      Effect.mapError((cause) =>
        failure("start", "Claude Code sign-in stopped unexpectedly.", cause),
      ),
      Effect.forkScoped,
    );
    const stdin = yield* Queue.unbounded<string>();
    yield* Stream.fromQueue(stdin).pipe(
      Stream.encodeText,
      Stream.run(child.stdin),
      Effect.ignore,
      Effect.forkScoped,
    );
    const printedUrl = yield* Deferred.make<string>();
    yield* child.stdout.pipe(
      Stream.decodeText(),
      Stream.splitLines,
      Stream.runForEach((line) => {
        const url = extractClaudeSignInUrl(line);
        return url === undefined
          ? Effect.void
          : Deferred.succeed(printedUrl, url).pipe(Effect.asVoid);
      }),
      Effect.ignore,
      Effect.forkScoped,
    );
    yield* Stream.runDrain(child.stderr).pipe(Effect.ignore, Effect.forkScoped);

    const stoppedEarly = Fiber.join(exited).pipe(
      Effect.andThen(
        Effect.fail(failure("start", "Claude Code stopped before it showed a sign-in link.")),
      ),
    );
    const useOpenedUrl = sameMachine && capturing;
    // If Claude skips $BROWSER in server mode (e.g. headless/SSH), fall back to the printed link.
    const [url, fromOpenedBrowser] = yield* Effect.raceFirst(
      useOpenedUrl
        ? Effect.raceFirst(
            Deferred.await(openedUrl).pipe(
              Effect.map((u): readonly [string, boolean] => [u, true]),
            ),
            Deferred.await(printedUrl).pipe(
              Effect.flatMap((u) =>
                Effect.sleep(OPENED_URL_FALLBACK_GRACE).pipe(
                  Effect.andThen(readCaptured),
                  Effect.andThen(Deferred.poll(openedUrl)),
                  Effect.flatMap((opt) =>
                    Option.isSome(opt)
                      ? opt.value.pipe(
                          Effect.map((opened): readonly [string, boolean] => [opened, true]),
                        )
                      : Effect.succeed<readonly [string, boolean]>([u, false]),
                  ),
                ),
              ),
            ),
          )
        : Deferred.await(printedUrl).pipe(
            Effect.map((u): readonly [string, boolean] => [u, false]),
          ),
      stoppedEarly,
    );
    const acceptsCodeCallback = !fromOpenedBrowser || !claudeSignInUsesLoopbackCallback(url);
    let submitted = false;
    yield* context.setInteraction(
      {
        type: "browser",
        id: context.flowId,
        url,
        requiresConsent: false,
        // A localhost redirect completes automatically; claude.ai's code page shows a code to paste back.
        acceptsCallback: acceptsCodeCallback,
        callbackKind: "code",
      },
      undefined,
      acceptsCodeCallback
        ? // Untraced, and never logged: the argument is the one-time code.
          Effect.fnUntraced(function* (pasted: string) {
            const code = pasted.trim();
            if (submitted) {
              return yield* failure(
                "complete",
                "A code was already sent. Start sign-in again to retry.",
              );
            }
            if (code.length === 0 || code.length > MAX_CODE_LENGTH || /\s/u.test(code)) {
              return yield* failure(
                "complete",
                "Paste the code that claude.ai shows, then try again.",
              );
            }
            submitted = true;
            yield* Queue.offer(stdin, `${code}\n`);
            yield* context.verifying;
          })
        : undefined,
    );

    const exitCode = yield* Fiber.join(exited);
    yield* context.verifying;
    if (exitCode !== 0) {
      return yield* failure("start", "Claude Code could not finish sign-in. Start sign-in again.");
    }
    if (!(yield* isSignedIn(env, directory))) {
      return yield* failure(
        "start",
        "Claude Code did not report a signed-in account. Start sign-in again.",
      );
    }
    const account = yield* withServices(readClaudeScratchAccount(scratch));
    const credential = claudeCredentialFromOauth(
      yield* withServices(readClaudeSavedOauth(scratch, env)),
      account,
    );
    // Sessions never refresh, so a sign-in without a refresh token would stop working in hours.
    if (credential === undefined || !credential.oauth.refreshToken) {
      return yield* failure(
        "start",
        "Claude Code signed in but saved no renewable sign-in. Start sign-in again.",
      );
    }
    yield* options.credentials
      .set(encodeClaudeCredential(credential), { signIn: true })
      .pipe(
        Effect.mapError((cause) =>
          failure("complete", "Could not save the Claude sign-in on this machine.", cause),
        ),
      );
    yield* options.onChanged;
  });

  const logout = Effect.gen(function* () {
    yield* options.credentials.remove.pipe(
      Effect.mapError((cause) => failure("logout", "Could not sign out of Claude Code.", cause)),
    );
    yield* removeSharedClaudeCredentials(options.sharedHomePath).pipe(
      Effect.provideService(FileSystem.FileSystem, fileSystem),
      Effect.provideService(Path.Path, path),
      Effect.ignore,
    );
    yield* options.onChanged;
    return "Signed out of Claude Code.";
  });

  const controller: ProviderAuthController = yield* ProviderAuthFlow.make({
    instanceId: options.instanceId,
    credentialBinding: options.credentials.binding,
    methods: Effect.succeed(CLAUDE_AUTH_METHODS),
    defaultMethodId: "claudeai",
    authenticate,
    logout,
  });
  return controller;
});
