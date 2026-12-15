/**
 * Forge account sign-in and its check (port plan §7.4). Each sign-in runs the managed `gh` or
 * `glab` in a scratch profile with a from-scratch environment, never the user's own config; the
 * token it leaves is read back into the vault as S4's `{data, account}` record and the scratch
 * profile is deleted. The account's own profile is then written from the vault.
 */
import {
  type AccountForgeKind,
  type AccountId,
  type AccountRecord,
  AccountSignInError,
  type AccountSignInPrompt,
  FORGE_DEFAULT_HOSTS,
  type ForgeActingAccount,
  type ForgeActingAccountInput,
  forgeDeviceSignInAvailable,
  forgeAuthority,
  isAccountForgeKind,
} from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import { readSourceControlHostSettings } from "@noli/source-control-core/shared/definition";
import * as GitHubClient from "@noli/source-control-github/shared/definition";
import * as ManagedCli from "@noli/source-control-core/server/ManagedCli";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Deferred from "effect/Deferred";
import type * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";

import * as Redacted from "effect/Redacted";
import * as Scope from "effect/Scope";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerConfig from "../config.ts";
import { localProfileId } from "../sourceControl/accountRouting.ts";
import { profileSettings, forgeScopePatch } from "../sourceControl/profileEnvironment.ts";
import { ServerSettingsService } from "../serverSettings.ts";
import { FleetSecretSync } from "../fleet/FleetSecretSync.ts";
import {
  type ClientSignIn,
  FORGE_TOOLS,
  type ForgeCredentialRecord,
  readClientSignIn,
  readForgeCredential,
  saveForgeCredential,
  writeForgeProfile,
} from "./ForgeCredential.ts";
import {
  type ForgeProfile,
  ForgeProfiles,
  forgeProfile,
  forgeSignInProfile,
  prepareForgeProfile,
  profileEnvironment,
} from "./ForgeProfiles.ts";

const CLIENT_NAMES: Record<AccountForgeKind, string> = { github: "gh", gitlab: "glab" };
const FORGE_NAMES: Record<AccountForgeKind, string> = { github: "GitHub", gitlab: "GitLab" };

// GitHub documents 900 s for its device codes; GitLab's 300 s is Doorkeeper's default [INFERENCE].
const DEVICE_CODE_LIFETIME_MS: Record<AccountForgeKind, number> = {
  github: 15 * 60_000,
  gitlab: 5 * 60_000,
};
const DEVICE_SIGN_IN_TIMEOUT: Duration.Input = "16 minutes";
const PROMPT_TIMEOUT: Duration.Input = "60 seconds";
const CLIENT_TIMEOUT: Duration.Input = "60 seconds";
const OUTPUT_LIMIT = 64 * 1024;

export interface ClientOutput {
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
}

// `gh api user` names the account `login`; `glab api user` names it `username`.
const decodeForgeUser = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      login: Schema.optionalKey(Schema.String),
      username: Schema.optionalKey(Schema.String),
    }),
  ),
);

/**
 * The code and address a device sign-in printed. gh 2.107 and glab 1.138 print "First copy your
 * one-time code: XXXX-XXXX"; gh on macOS prints "One-time code (XXXX-XXXX) copied to clipboard"
 * instead. Both print the verification URL, which the browser hook also echoes.
 */
export const parseDeviceSignInPrompt = (
  output: string,
): Omit<AccountSignInPrompt, "expiresAt"> | undefined => {
  const userCode = /one-time code(?::\s*|\s*\(\s*)([A-Z0-9]{4,}(?:-[A-Z0-9]{4,})*)/i.exec(
    output,
  )?.[1];
  const addresses = (output.match(/https?:\/\/[^\s'"<>]+/g) ?? []).map((address) =>
    address.replace(/[.,;)]+$/, ""),
  );
  const verificationUri = addresses.find((address) => /device/i.test(address)) ?? addresses[0];
  return userCode === undefined || verificationUri === undefined
    ? undefined
    : { userCode, verificationUri };
};

// What `gh auth status` and `glab auth status` print when the host refused the stored token, as
// opposed to a host they could not reach.
const REFUSED =
  /invalid|expired|revoked|bad credentials|unauthori[sz]ed|\b401\b|not logged in|no token|authentication failed/i;

/** Maps a client's `auth status` in the account's profile onto a sign-in report. */
export const forgeStatusReport = (
  output: ClientOutput,
  account: { readonly login: string; readonly host: string },
): AccountStore.AccountSignInReport => {
  if (output.exitCode === 0) {
    return { status: "authenticated", login: account.login, host: account.host };
  }
  const detail = `${output.stderr}\n${output.stdout}`
    .split("\n")
    .map((line) => line.replace(/^\s*(?:[!✓×✗Xx-]\s+)*/, "").trim())
    .find((line) => REFUSED.test(line));
  return detail === undefined ? { status: "unknown" } : { status: "unauthenticated", detail };
};

const failureReason = (output: string): AccountSignInError["reason"] =>
  /expired/i.test(output) ? "expired" : /denied|access_denied/i.test(output) ? "denied" : "failed";

const lastLines = (text: string) =>
  text
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0)
    .slice(-3)
    .join(" ")
    .slice(0, 400);

const signInError = (reason: AccountSignInError["reason"], detail: string) =>
  new AccountSignInError({ reason, detail });

export class ForgeAccounts extends Context.Service<
  ForgeAccounts,
  {
    /** Starts the account's device sign-in, replacing any pending one, and returns its code. */
    readonly startSignIn: (id: AccountId) => Effect.Effect<AccountSignInPrompt, AccountSignInError>;
    /** The account once the sign-in `startSignIn` began finishes. */
    readonly waitForSignIn: (id: AccountId) => Effect.Effect<AccountRecord, AccountSignInError>;
    readonly cancelSignIn: (id: AccountId) => Effect.Effect<void>;
    /** Signs the account in with a pasted personal access token. */
    readonly signInWithToken: (
      id: AccountId,
      token: Redacted.Redacted<string>,
    ) => Effect.Effect<AccountRecord, AccountSignInError>;
    /**
     * Writes the account's profile from the vault and runs the client's `auth status` in it, so
     * the account follows what the forge says of its credential.
     */
    readonly check: (id: AccountId) => Effect.Effect<void>;
    /** The account a forge write in a checkout acts as: its binding, shown before the write. */
    readonly acting: (input: ForgeActingAccountInput) => Effect.Effect<ForgeActingAccount>;
  }
>()("noli/forge/ForgeAccounts") {}

interface PendingSignIn {
  readonly result: Deferred.Deferred<AccountRecord, AccountSignInError>;
  readonly fiber: Fiber.Fiber<void>;
}

const make = Effect.gen(function* () {
  const store = yield* AccountStore.AccountStore;
  const profiles = yield* ForgeProfiles;
  const config = yield* ServerConfig.ServerConfig;
  const secretSync = yield* FleetSecretSync;
  const cli = yield* ManagedCli.ManagedCli;
  const settings = yield* ServerSettingsService;
  const notifyBound = (changes: ReadonlyMap<AccountId, AccountForgeKind>) => {
    const notify = settings.notifyForgeLogins;
    if (!changes.size) return Effect.void;
    return settings.getSettings.pipe(
      Effect.flatMap((current) => {
        const bound = new Set([
          ...Object.values(current.forgeHostAccounts),
          ...Object.values(current.localForgeHostAccounts ?? {}),
          ...Object.values(current.projectSettingsOverrides).flatMap((p) =>
            Object.values(p.forgeHostAccounts ?? {}),
          ),
        ]);
        const kinds = new Set([...changes].filter(([id]) => bound.has(id)).map(([, kind]) => kind));
        return kinds.size ? notify([...kinds]) : Effect.void;
      }),
      Effect.catch(() => notify([...new Set(changes.values())])),
    );
  };
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const inherited = yield* HostProcess.Environment;
  const platform = yield* HostProcess.Platform;
  const serviceScope = yield* Scope.Scope;
  const pending = new Map<AccountId, PendingSignIn>();

  const services = yield* Effect.context<
    ServerSecretStore.ServerSecretStore | FileSystem.FileSystem | Path.Path
  >();
  const local = <A, E>(
    effect: Effect.Effect<
      A,
      E,
      ServerSecretStore.ServerSecretStore | FileSystem.FileSystem | Path.Path
    >,
  ) => Effect.provide(effect, services);

  const forgeAccount = Effect.fnUntraced(function* (id: AccountId) {
    const account = (yield* store.list).find((candidate) => candidate.id === id);
    if (account === undefined) {
      return yield* signInError("not_found", "That account no longer exists.");
    }
    if (!isAccountForgeKind(account.kind)) {
      return yield* signInError("unsupported", "Only GitHub and GitLab accounts sign in here.");
    }
    const kind: AccountForgeKind = account.kind;
    return {
      account,
      kind,
      host: forgeAuthority(account.identity.host ?? FORGE_DEFAULT_HOSTS[kind]),
    };
  });

  const runClient = Effect.fnUntraced(function* (input: {
    readonly executable: string;
    readonly tool: ManagedCli.ManagedCliTool;
    readonly profile: ForgeProfile;
    readonly args: ReadonlyArray<string>;
    readonly stdin?: string;
    readonly env?: NodeJS.ProcessEnv;
    readonly onOutput?: (output: string) => Effect.Effect<void>;
  }) {
    const env = profileEnvironment({
      path,
      profile: input.profile,
      tool: input.tool,
      inherited,
      platform,
      env: input.env,
    });
    const child = yield* spawner.spawn(
      ChildProcess.make(input.executable, input.args, {
        cwd: input.profile.home,
        env,
        extendEnv: false,
        stdin: input.stdin === undefined ? "ignore" : Stream.encodeText(Stream.make(input.stdin)),
        forceKillAfter: "1 second",
      }),
    );
    const streams = { stdout: "", stderr: "" };
    const collect = (name: "stdout" | "stderr", stream: typeof child.stdout) =>
      stream.pipe(
        Stream.decodeText(),
        Stream.runForEach((chunk) => {
          streams[name] = (streams[name] + chunk).slice(-OUTPUT_LIMIT);
          return input.onOutput?.(`${streams.stderr}\n${streams.stdout}`) ?? Effect.void;
        }),
      );
    yield* Effect.all([collect("stdout", child.stdout), collect("stderr", child.stderr)], {
      concurrency: 2,
      discard: true,
    });
    const exitCode = yield* child.exitCode;
    return { exitCode: Number(exitCode), ...streams } satisfies ClientOutput;
  }, Effect.scoped);

  const resolveClient = Effect.fnUntraced(function* (kind: AccountForgeKind) {
    const executable = yield* cli.resolve(FORGE_TOOLS[kind]);
    if (executable === null) {
      return yield* signInError("not_installed", ManagedCli.notInstalledDetail(FORGE_TOOLS[kind]));
    }
    return executable;
  });

  const removeProfile = (profile: ForgeProfile) =>
    fs.remove(profile.root, { recursive: true, force: true }).pipe(Effect.ignore);

  /** A fresh scratch profile, removed when the scope closes. */
  const scratchProfile = Effect.fnUntraced(function* (id: AccountId) {
    const scratch = forgeSignInProfile(path, config.stateDir, id);
    yield* removeProfile(scratch);
    yield* Effect.addFinalizer(() => removeProfile(scratch));
    yield* local(prepareForgeProfile(scratch)).pipe(
      Effect.mapError(() => signInError("storage", "The sign-in profile could not be created.")),
    );
    return scratch;
  });

  const check: ForgeAccounts["Service"]["check"] = Effect.fn("ForgeAccounts.check")(
    function* (id) {
      const { account, kind, host } = yield* forgeAccount(id);
      const record = yield* local(readForgeCredential(id, kind));
      if (Option.isNone(record)) {
        if (account.state !== "ready") return;
        return yield* store.reportSignIn(id, {
          status: "unauthenticated",
          detail: "This machine holds no credential for the account. Sign in again.",
        });
      }
      const profile = forgeProfile(path, config.stateDir, id);
      yield* local(writeForgeProfile(profile, record.value));
      const executable = yield* cli.resolve(FORGE_TOOLS[kind]);
      if (executable === null) return;
      const output = yield* runClient({
        executable,
        tool: FORGE_TOOLS[kind],
        profile,
        args: ["auth", "status", "--hostname", host],
      }).pipe(Effect.timeout(CLIENT_TIMEOUT));
      yield* store.reportSignIn(
        id,
        forgeStatusReport(output, { login: record.value.account.login, host }),
      );
    },
    Effect.scoped,
    Effect.catchCause((cause) => Effect.logWarning("Could not check a forge account", cause)),
  );

  /** The login the forge gives the scratch profile's credential, confirming it works. */
  const confirmLogin = Effect.fnUntraced(function* (input: {
    readonly executable: string;
    readonly kind: AccountForgeKind;
    readonly host: string;
    readonly scratch: ForgeProfile;
  }) {
    const refused = signInError(
      "failed",
      `Signed in, but ${FORGE_NAMES[input.kind]} would not say which account it belongs to.`,
    );
    const output = yield* runClient({
      executable: input.executable,
      tool: FORGE_TOOLS[input.kind],
      profile: input.scratch,
      args: ["api", "user", "--hostname", input.host],
    }).pipe(
      Effect.timeout(CLIENT_TIMEOUT),
      Effect.mapError(() => refused),
    );
    if (output.exitCode !== 0) return yield* refused;
    const user = decodeForgeUser(output.stdout);
    const login = Option.isSome(user)
      ? input.kind === "github"
        ? user.value.login
        : user.value.username
      : undefined;
    return login !== undefined && login.length > 0 ? login : yield* refused;
  });

  /** Stores what the client's sign-in left and makes the account ready with its login. */
  const complete = Effect.fnUntraced(function* (input: {
    readonly id: AccountId;
    readonly kind: AccountForgeKind;
    readonly host: string;
    readonly method: "device" | "token";
    readonly executable: string;
    readonly scratch: ForgeProfile;
    readonly signIn: ClientSignIn | undefined;
  }) {
    const { id, kind, host, signIn } = input;
    if (signIn === undefined) {
      return yield* signInError(
        "failed",
        `${CLIENT_NAMES[kind]} finished but stored no credential for ${host}.`,
      );
    }
    const login = yield* confirmLogin(input);
    const record: ForgeCredentialRecord = {
      kind,
      format: `${kind}-${input.method}`,
      account: { ...signIn.account, host, login, method: input.method },
      data: signIn.data,
      obtainedAt: DateTime.formatIso(yield* DateTime.now),
    };
    const { account } = yield* forgeAccount(id);
    const storageFailed = () =>
      signInError("storage", "The sign-in could not be saved on this machine.");
    yield* local(saveForgeCredential(id, record)).pipe(Effect.mapError(storageFailed));
    yield* local(writeForgeProfile(forgeProfile(path, config.stateDir, id), record)).pipe(
      Effect.mapError(storageFailed),
    );
    // The lease moves here before the account turns ready and its refresher starts.
    yield* store
      .noteCredentialReplaced(id, { signedIn: true })
      .pipe(Effect.mapError(storageFailed));
    yield* store
      .reportSignIn(id, { status: "authenticated", login, host })
      .pipe(Effect.mapError(storageFailed));
    // A new sign-in may change permissions without changing the login. Routine
    // background renewals do not pass through this path.
    if (account.state === "ready" && account.identity.login === login)
      yield* notifyBound(new Map([[id, kind]]));
    // The first sign-in follows the account's sharing scope. Check and set the
    // default in one settings mutation so another sign-in cannot replace it.
    yield* settings
      .reconcileForgeAssignments({ host, id, scope: account.scope })
      .pipe(
        Effect.catchCause((cause) =>
          Effect.logWarning("Could not make a signed-in forge account its host's default", cause),
        ),
      );
    yield* check(id);
    return (yield* forgeAccount(id)).account;
  });

  // A failed sign-in shows its reason on an account still waiting for one; a signed-in account
  // keeps its working credential.
  const recordFailure = (id: AccountId, error: AccountSignInError) =>
    error.reason === "cancelled" || error.reason === "not_found"
      ? Effect.void
      : store.list.pipe(
          Effect.flatMap((accounts) =>
            accounts.find((account) => account.id === id)?.state === "needs_sign_in"
              ? store.reportSignIn(id, { status: "unauthenticated", detail: error.detail })
              : Effect.void,
          ),
          Effect.ignore,
        );

  const browserHook = Effect.fnUntraced(function* (scratch: ForgeProfile) {
    if (platform === "win32") return {};
    // The clients open the verification URL with this; it prints the URL instead.
    const hook = path.join(scratch.root, "print-url.sh");
    yield* fs.writeFileString(hook, "#!/bin/sh\nprintf 'Open this URL: %s\\n' \"$1\" >&2\n", {
      mode: 0o700,
    });
    return { GH_BROWSER: hook, GLAB_BROWSER: hook, BROWSER: hook };
  });

  const deviceSignIn = Effect.fnUntraced(function* (input: {
    readonly id: AccountId;
    readonly kind: AccountForgeKind;
    readonly host: string;
    readonly prompt: Deferred.Deferred<AccountSignInPrompt, AccountSignInError>;
  }) {
    const { kind, host } = input;
    const executable = yield* resolveClient(kind);
    const scratch = yield* scratchProfile(input.id);
    const env = yield* browserHook(scratch).pipe(
      Effect.mapError(() => signInError("storage", "The sign-in profile could not be created.")),
    );
    const args =
      kind === "github"
        ? [
            "auth",
            "login",
            "--web",
            "--hostname",
            host,
            "--git-protocol",
            "https",
            "--insecure-storage",
            "--skip-ssh-key",
            // The server may be remote; the client shows the code.
            "--clipboard=false",
          ]
        : [
            "auth",
            "login",
            "--hostname",
            host,
            "--device",
            "--insecure-storage",
            "--git-protocol",
            "https",
            "--api-protocol",
            "https",
            "--api-host",
            host,
          ];
    const output = yield* runClient({
      executable,
      tool: FORGE_TOOLS[kind],
      profile: scratch,
      args,
      env,
      onOutput: (text) => {
        const parsed = parseDeviceSignInPrompt(text);
        if (parsed === undefined) return Effect.void;
        return Clock.currentTimeMillis.pipe(
          Effect.flatMap((now) =>
            Deferred.succeed(input.prompt, {
              ...parsed,
              expiresAt: now + DEVICE_CODE_LIFETIME_MS[kind],
            }),
          ),
          Effect.asVoid,
        );
      },
    }).pipe(
      Effect.mapError(() => signInError("failed", `${CLIENT_NAMES[kind]} could not be started.`)),
      Effect.timeoutOrElse({
        duration: DEVICE_SIGN_IN_TIMEOUT,
        orElse: () => Effect.fail(signInError("expired", "The sign-in code expired.")),
      }),
    );
    if (output.exitCode !== 0) {
      const text = `${output.stderr}\n${output.stdout}`;
      return yield* signInError(
        failureReason(text),
        lastLines(text) || `${CLIENT_NAMES[kind]} auth login failed.`,
      );
    }
    return yield* complete({
      id: input.id,
      kind,
      host,
      method: "device",
      executable,
      scratch,
      signIn: yield* local(readClientSignIn(scratch, kind, host)),
    });
  }, Effect.scoped);

  const cancelSignIn: ForgeAccounts["Service"]["cancelSignIn"] = Effect.fn(
    "ForgeAccounts.cancelSignIn",
  )(function* (id) {
    const entry = pending.get(id);
    if (entry !== undefined) yield* Fiber.interrupt(entry.fiber);
  });

  const startSignIn: ForgeAccounts["Service"]["startSignIn"] = Effect.fn(
    "ForgeAccounts.startSignIn",
  )(function* (id) {
    const { kind, host } = yield* forgeAccount(id);
    if (!forgeDeviceSignInAvailable(kind, host)) {
      return yield* signInError(
        "unsupported",
        `${host} has no device sign-in for ${CLIENT_NAMES[kind]} without an OAuth application registered there. Paste a personal access token instead.`,
      );
    }
    yield* cancelSignIn(id);
    const prompt = yield* Deferred.make<AccountSignInPrompt, AccountSignInError>();
    const result = yield* Deferred.make<AccountRecord, AccountSignInError>();
    const cancelled = signInError("cancelled", "The sign-in was cancelled.");
    const fiber = yield* deviceSignIn({ id, kind, host, prompt }).pipe(
      Effect.tapError((error) =>
        Effect.andThen(Deferred.fail(prompt, error), recordFailure(id, error)),
      ),
      Effect.exit,
      Effect.flatMap((exit) => Deferred.done(result, exit)),
      Effect.onInterrupt(() =>
        Effect.andThen(Deferred.fail(prompt, cancelled), Deferred.fail(result, cancelled)),
      ),
      Effect.asVoid,
      Effect.forkIn(serviceScope),
    );
    pending.set(id, { result, fiber });
    return yield* Deferred.await(prompt).pipe(
      Effect.timeoutOrElse({
        duration: PROMPT_TIMEOUT,
        orElse: () =>
          Effect.andThen(
            Fiber.interrupt(fiber),
            Effect.fail(
              signInError("failed", `${CLIENT_NAMES[kind]} printed no sign-in code in time.`),
            ),
          ),
      }),
    );
  });

  const waitForSignIn: ForgeAccounts["Service"]["waitForSignIn"] = Effect.fn(
    "ForgeAccounts.waitForSignIn",
  )(function* (id) {
    const entry = pending.get(id);
    if (entry === undefined) {
      return yield* signInError("not_started", "No sign-in is running for this account.");
    }
    return yield* Deferred.await(entry.result);
  });

  const signInWithToken: ForgeAccounts["Service"]["signInWithToken"] = Effect.fn(
    "ForgeAccounts.signInWithToken",
  )(
    function* (id, token) {
      const { kind, host } = yield* forgeAccount(id);
      const executable = yield* resolveClient(kind);
      const scratch = yield* scratchProfile(id);
      const secret = Redacted.value(token);
      const args =
        kind === "github"
          ? [
              "auth",
              "login",
              "--with-token",
              "--hostname",
              host,
              "--git-protocol",
              "https",
              "--insecure-storage",
            ]
          : [
              "auth",
              "login",
              "--hostname",
              host,
              "--stdin",
              "--insecure-storage",
              "--git-protocol",
              "https",
              "--api-protocol",
              "https",
              "--api-host",
              host,
            ];
      const output = yield* runClient({
        executable,
        tool: FORGE_TOOLS[kind],
        profile: scratch,
        args,
        stdin: `${secret}\n`,
      }).pipe(
        Effect.timeout(CLIENT_TIMEOUT),
        Effect.mapError(() =>
          signInError("failed", `${CLIENT_NAMES[kind]} could not check the token.`),
        ),
      );
      if (output.exitCode !== 0) {
        const text = `${output.stderr}\n${output.stdout}`.replaceAll(secret, "[token]");
        return yield* signInError(
          "failed",
          lastLines(text) || `${FORGE_NAMES[kind]} refused the token.`,
        );
      }
      return yield* complete({
        id,
        kind,
        host,
        method: "token",
        executable,
        scratch,
        signIn: yield* local(readClientSignIn(scratch, kind, host)),
      });
    },
    Effect.scoped,
    (effect, id) => Effect.tapError(effect, (error) => recordFailure(id, error)),
  );

  // At startup, and after a credential arrives from the fleet.
  yield* store.list.pipe(
    Effect.flatMap((accounts) =>
      Effect.forEach(
        accounts.filter((account) => isAccountForgeKind(account.kind)),
        (account) => check(account.id),
        { discard: true },
      ),
    ),
    Effect.forkScoped,
  );
  yield* secretSync.changes.pipe(
    Stream.runForEach((change) =>
      change._tag === "Installed"
        ? check(change.accountId)
        : change._tag === "Removed"
          ? removeProfile(forgeProfile(path, config.stateDir, change.accountId))
          : Effect.void,
    ),
    Effect.forkScoped,
  );

  // A renewed credential (the refresher's rotation) raises the account's generation; the account's
  // own profile, which the server's `gh` and `glab` read on every run, follows it.
  const rewriteProfile = (id: AccountId, kind: AccountForgeKind) =>
    local(
      readForgeCredential(id, kind).pipe(
        Effect.flatMap((record) =>
          Option.isSome(record)
            ? writeForgeProfile(forgeProfile(path, config.stateDir, id), record.value)
            : Effect.void,
        ),
      ),
    ).pipe(
      Effect.catchCause((cause) =>
        Effect.logWarning("Could not rewrite a forge account's profile", cause),
      ),
    );
  let previousAccounts: Map<AccountId, AccountRecord> | undefined;
  let machineOnly = new Set<AccountId>();
  const reconcile = Effect.fn("ForgeAccounts.reconcile")(function* (ids: Set<AccountId>) {
    const patch = forgeScopePatch(yield* settings.getSettings, ids);
    if (patch) yield* settings.reconcileForgeAssignments({ localIds: ids });
  });
  yield* store.changes.pipe(
    Stream.runForEach((accounts) => {
      const changed: Array<{ readonly id: AccountId; readonly kind: AccountForgeKind }> = [];
      const seen = new Map<AccountId, AccountRecord>();
      const identityChanged = new Map<AccountId, AccountForgeKind>();
      for (const account of accounts) {
        if (!isAccountForgeKind(account.kind)) continue;
        seen.set(account.id, account);
        const previous = previousAccounts?.get(account.id);
        if (
          previousAccounts &&
          (!previous ||
            previous.identity.login !== account.identity.login ||
            previous.identity.host !== account.identity.host ||
            previous.state !== account.state ||
            previous.scope !== account.scope ||
            previous.enabled !== account.enabled ||
            previous.awaitingFleetCredential !== account.awaitingFleetCredential)
        )
          identityChanged.set(account.id, account.kind);
        if (previous && previous.credentialGeneration !== account.credentialGeneration) {
          changed.push({ id: account.id, kind: account.kind });
        }
      }
      const ids = new Set(
        accounts
          .filter((a) => isAccountForgeKind(a.kind) && a.scope === "this_machine")
          .map((a) => a.id),
      );
      const migrate = [...ids].some((id) => !machineOnly.has(id));
      machineOnly = ids;
      const removedTools: Record<string, "gh" | "glab"> = {};
      if (previousAccounts)
        for (const previous of previousAccounts.values()) {
          if (!seen.has(previous.id) && isAccountForgeKind(previous.kind)) {
            identityChanged.set(previous.id, previous.kind);
            const host = previous.identity.host?.toLowerCase();
            if (host && host !== FORGE_DEFAULT_HOSTS[previous.kind])
              removedTools[forgeAuthority(host)] = FORGE_TOOLS[previous.kind];
          }
        }
      previousAccounts = seen;
      return Effect.andThen(
        Effect.andThen(
          Object.keys(removedTools).length
            ? settings
                .updateSettings({ forgeHostTools: removedTools })
                .pipe(
                  Effect.catch(() =>
                    Effect.logWarning("Could not retain the client of a removed forge account"),
                  ),
                )
            : Effect.void,
          migrate
            ? reconcile(ids).pipe(
                Effect.catch(() => Effect.logWarning("Could not reconcile forge assignments")),
              )
            : Effect.void,
        ),
        Effect.forEach(changed, ({ id, kind }) => rewriteProfile(id, kind), {
          discard: true,
        }).pipe(Effect.andThen(notifyBound(identityChanged))),
      );
    }),
    Effect.forkScoped,
  );

  const acting: ForgeAccounts["Service"]["acting"] = Effect.fn("ForgeAccounts.acting")(
    function* (input) {
      if ("projectId" in input && !isAccountForgeKind(input.kind)) {
        const { kind, host } = input;
        const current = yield* settings.credentialSettings.pipe(Effect.orElseSucceed(() => null));
        const id = localProfileId(current, input);
        if (!current || !profileSettings(current, kind, id))
          return { host, source: "none", apiCredential: "blocked" } as const;
        return id
          ? ({
              host,
              source: "account",
              profileLabel: current.sourceControlProfiles[id]!.label,
            } as const)
          : ({ host, source: "own" } as const);
      }
      const binding = yield* profiles.bind(
        input.kind === "github" ? "gh" : "glab",
        "cwd" in input ? { cwd: input.cwd } : { projectId: input.projectId, host: input.host },
      );
      const host = binding.host;
      const blocked = { host, source: "none", apiCredential: "blocked" } as const;
      if (binding.kind === "none" && binding.blocked) return blocked;
      if (input.kind === "github") {
        const current = yield* settings.credentialSettings.pipe(Effect.orElseSucceed(() => null));
        if (!current) return blocked;
        const saved = readSourceControlHostSettings(
          GitHubClient.settings,
          current.sourceControlHosts.github,
        );
        if (saved.hosts[host]?.enabled === false) return blocked;
        if (binding.kind !== "account" && saved.tokens[host])
          return { host, source: "account", apiCredential: "saved" } as const;
      }
      if (binding.kind !== "account") return { host, source: binding.kind };
      const login = (yield* store.list).find((account) => account.id === binding.accountId)
        ?.identity.login;
      return {
        host: binding.host,
        source: "account",
        accountId: binding.accountId,
        ...(login === undefined ? {} : { login }),
      } satisfies ForgeActingAccount;
    },
  );

  return ForgeAccounts.of({
    startSignIn,
    waitForSignIn,
    cancelSignIn,
    signInWithToken,
    check,
    acting,
  });
});

export const layer = Layer.effect(ForgeAccounts, make);
