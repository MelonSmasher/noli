/**
 * Private `gh` and `glab` profiles, one per forge account (port plan §7.2), and the environment a
 * managed run of either client gets.
 */
import { makeAssignmentIndex, resolveAccount } from "../sourceControl/accountRouting.ts";
import { checkoutProfile } from "@noli/source-control-core/server/SourceControlHost";
import * as Option from "effect/Option";
import { AccountStore } from "../accounts/AccountStore.ts";
import { ServerSecretStore } from "../auth/ServerSecretStore.ts";
import { readForgeCredential } from "./ForgeCredential.ts";
import {
  checkoutProject,
  repositoryOwner,
  profileHome,
  writeRevision,
  writeProvider,
} from "../sourceControl/profileEnvironment.ts";
import { isSameOrInsideProjectPath, normalizeProjectPathForComparison } from "@noli/shared/path";
import {
  forgeAuthority,
  type AccountId,
  type ProjectId,
  type ServerSettings,
} from "@noli/contracts";
import { parseGitRemoteHost } from "@noli/source-control-core/shared/definition";
import { webHost as gitLabWebHost } from "@noli/source-control-gitlab/shared/definition";
import { blockedMessages, type ManagedCliTool } from "@noli/source-control-core/server/ManagedCli";
import type { SourceControlProcessInput } from "@noli/source-control-core/server/SourceControlHost";
import * as Data from "effect/Data";
import * as Exit from "effect/Exit";
import * as Context from "effect/Context";
import * as Cache from "effect/Cache";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Redacted from "effect/Redacted";
import * as Random from "effect/Random";
import { stringify as stringifyYaml } from "yaml";

import { ServerConfig } from "../config.ts";
import * as ProjectStore from "../orchestration-v2/ProjectStore.ts";
import { makeOwnerOnly } from "../ownerOnlyDirectory.ts";
import * as ProcessRunner from "../processRunner.ts";
import { ServerSettingsService } from "../serverSettings.ts";

/** A forge account's client profile: `<stateDir>/forge-clients/<accountId>`. */
export interface ForgeProfile {
  readonly root: string;
  /** `HOME`; the XDG directories and `TMPDIR` live inside it. */
  readonly home: string;
  /** `XDG_RUNTIME_DIR`; the D-Bus address names a socket in it that never exists. */
  readonly runtime: string;
  /** `GH_CONFIG_DIR`: `config.yml` and `hosts.yml`. */
  readonly gh: string;
  /** `GLAB_CONFIG_DIR`: `config.yml`. */
  readonly glab: string;
}

const profileAt = (path: Path.Path, root: string): ForgeProfile => ({
  root,
  home: path.join(root, "home"),
  runtime: path.join(root, "run"),
  gh: path.join(root, "gh"),
  glab: path.join(root, "glab"),
});

export const forgeProfile = (
  path: Path.Path,
  stateDir: string,
  accountId: AccountId,
): ForgeProfile => profileAt(path, path.join(stateDir, "forge-clients", accountId));

/** Where a sign-in runs, apart from the account's profile; removed when the sign-in ends. */
export const forgeSignInProfile = (
  path: Path.Path,
  stateDir: string,
  accountId: AccountId,
): ForgeProfile => profileAt(path, path.join(stateDir, "forge-clients", `${accountId}.sign-in`));

/**
 * The access-only copy an agent session gets, inside the account's root so removing the account
 * removes it: on the lease holder the account's own profile holds the refresh pair.
 */
export const forgeAgentProfile = (
  path: Path.Path,
  stateDir: string,
  accountId: AccountId,
): ForgeProfile => profileAt(path, path.join(stateDir, "forge-clients", accountId, "agent"));

/** An empty profile: a run with no bound account, when this machine's own login is off. */
export const forgeNoLoginProfile = (path: Path.Path, stateDir: string): ForgeProfile =>
  profileAt(path, path.join(stateDir, "forge-clients", "no-login"));

/** The file a signed-in profile holds for `tool`; without it the profile has no login. */
export const forgeProfileConfigFile = (
  path: Path.Path,
  profile: ForgeProfile,
  tool: ManagedCliTool,
): string =>
  tool === "gh" ? path.join(profile.gh, "hosts.yml") : path.join(profile.glab, "config.yml");

const homeDirectories = (path: Path.Path, home: string) => ({
  XDG_CONFIG_HOME: path.join(home, ".config"),
  XDG_CACHE_HOME: path.join(home, ".cache"),
  XDG_DATA_HOME: path.join(home, ".local", "share"),
  XDG_STATE_HOME: path.join(home, ".local", "state"),
  TMPDIR: path.join(home, "tmp"),
});

/**
 * Update checks, telemetry, prompts and helper downloads off. Each switch is documented in the
 * pinned client: gh 2.107 `gh help environment`, glab 1.138 `glab config --help`.
 */
export const CLIENT_SWITCHES: Record<ManagedCliTool, Readonly<Record<string, string>>> = {
  gh: {
    GH_NO_UPDATE_NOTIFIER: "1",
    GH_NO_EXTENSION_UPDATE_NOTIFIER: "1",
    GH_TELEMETRY: "0",
    GH_PROMPT_DISABLED: "1",
  },
  glab: {
    GLAB_CHECK_UPDATE: "false",
    GLAB_SEND_TELEMETRY: "false",
    GLAB_SHOW_WHATS_NEW: "false",
    GLAB_NOTIFY_SKILL_UPDATES: "false",
    GLAB_NO_PROMPT: "true",
    GLAB_NO_MINDER_PROMPT: "true",
    GLAB_DUO_CLI_AUTO_DOWNLOAD: "false",
    GLAB_DUO_CLI_AUTO_RUN: "false",
    GLAB_ORBIT_CLI_AUTO_DOWNLOAD: "false",
    GLAB_ORBIT_CLI_AUTO_RUN: "false",
    GLAB_MINDER_CLI_AUTO_DOWNLOAD: "false",
    GLAB_MINDER_CLI_AUTO_RUN: "false",
  },
};

/** Credentials and host selectors a profile run never carries, from the server or its caller. */
export const FORGE_CREDENTIAL_VARIABLES = [
  "GH_TOKEN",
  "GITHUB_TOKEN",
  "GH_ENTERPRISE_TOKEN",
  "GITHUB_ENTERPRISE_TOKEN",
  "GH_HOST",
  "GITLAB_TOKEN",
  "GITLAB_ACCESS_TOKEN",
  "OAUTH_TOKEN",
  "GL_TOKEN",
  "CI_JOB_TOKEN",
] as const;

// What a profile run still takes from the server: `PATH` so the clients find `git`, the user
// names, network proxies and CA bundles, and the variables Windows programs need to start.
const PASSTHROUGH = new Set([
  "PATH",
  "USER",
  "LOGNAME",
  "HTTP_PROXY",
  "HTTPS_PROXY",
  "ALL_PROXY",
  "NO_PROXY",
  "http_proxy",
  "https_proxy",
  "all_proxy",
  "no_proxy",
  "SSL_CERT_FILE",
  "SSL_CERT_DIR",
]);
const WINDOWS_PASSTHROUGH = new Set([
  ...[...PASSTHROUGH].map((name) => name.toUpperCase()),
  "SYSTEMROOT",
  "SYSTEMDRIVE",
  "WINDIR",
  "COMSPEC",
  "PATHEXT",
]);

/** A run with no bound forge account: this machine's own login, with the client switches set. */
export const ownLoginEnvironment = (
  tool: ManagedCliTool,
  env: NodeJS.ProcessEnv | undefined,
): NodeJS.ProcessEnv => ({ ...CLIENT_SWITCHES[tool], ...env });

/** The variables that point a client at `profile` and keep it off the owner's keyring. */
export const profileVariables = (
  path: Path.Path,
  profile: ForgeProfile,
  platform: NodeJS.Platform,
): Record<string, string> => {
  const directories = homeDirectories(path, profile.home);
  return {
    HOME: profile.home,
    USERPROFILE: profile.home,
    ...directories,
    ...(platform === "win32"
      ? {
          APPDATA: directories.XDG_CONFIG_HOME,
          LOCALAPPDATA: directories.XDG_DATA_HOME,
          TEMP: directories.TMPDIR,
          TMP: directories.TMPDIR,
        }
      : {}),
    XDG_RUNTIME_DIR: profile.runtime,
    // Set, never unset: with no address the clients' keyring library (godbus) falls back to
    // `/run/user/<uid>/bus` and reaches the owner's session keyring.
    DBUS_SESSION_BUS_ADDRESS: `unix:path=${path.join(profile.runtime, "dead-bus")}`,
    GH_CONFIG_DIR: profile.gh,
    GLAB_CONFIG_DIR: profile.glab,
    GLAB_USE_KEYRING: "false",
  };
};

/**
 * A run bound to `profile`, built from scratch: every inherited variable outside the passthrough
 * list is unset, the caller's `env` applies next, and the profile's own variables win over both.
 */
export const profileEnvironment = (input: {
  readonly path: Path.Path;
  readonly profile: ForgeProfile;
  readonly tool: ManagedCliTool;
  readonly inherited: NodeJS.ProcessEnv;
  readonly platform: NodeJS.Platform;
  readonly env: NodeJS.ProcessEnv | undefined;
}): NodeJS.ProcessEnv => {
  const { path, profile, platform } = input;
  const env: NodeJS.ProcessEnv = {};
  for (const [name, value] of Object.entries(input.inherited)) {
    const kept =
      platform === "win32" ? WINDOWS_PASSTHROUGH.has(name.toUpperCase()) : PASSTHROUGH.has(name);
    env[name] = kept ? value : undefined;
  }
  Object.assign(env, input.env);
  Object.assign(env, {
    ...profileVariables(path, profile, platform),
    LANG: "C.UTF-8",
    TERM: "dumb",
    NO_COLOR: "1",
    ...CLIENT_SWITCHES[input.tool],
  });
  for (const name of FORGE_CREDENTIAL_VARIABLES) env[name] = undefined;
  return env;
};

/**
 * What a profile holds (port plan §7.3): the access token alone, as on a machine that does not
 * hold the refresh lease, or the full pair. Expiry times are kept as the client wrote them.
 */
export type ForgeProfileCredential =
  | { readonly kind: "access"; readonly accessToken: string; readonly expiresAt?: string }
  | {
      readonly kind: "pair";
      readonly accessToken: string;
      readonly expiresAt: string;
      readonly refreshToken: string;
      readonly refreshExpiresAt?: string;
    };

export interface GhProfileAccount {
  readonly host: string;
  readonly login: string;
}

export interface GlabProfileAccount {
  readonly host: string;
  readonly login: string;
  readonly apiHost?: string;
  readonly apiProtocol?: "https" | "http";
  /** Present for an OAuth sign-in, whose token glab sends as a Bearer token. Absent for a PAT. */
  readonly oauth?: { readonly clientId?: string; readonly issuingClientId?: string };
}

/** Creates the profile's directories, owner-only. */
export const prepareForgeProfile = Effect.fn("ForgeProfiles.prepare")(function* (
  profile: ForgeProfile,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const { TMPDIR, ...xdg } = homeDirectories(path, profile.home);
  for (const directory of [
    profile.root,
    profile.home,
    profile.runtime,
    profile.gh,
    profile.glab,
    TMPDIR,
    ...Object.values(xdg),
  ]) {
    yield* fs.makeDirectory(directory, { recursive: true, mode: 0o700 });
  }
  yield* makeOwnerOnly(profile.root);
});

const writePrivateFile = Effect.fn("ForgeProfiles.writePrivateFile")(function* (
  file: string,
  content: string,
) {
  const fs = yield* FileSystem.FileSystem;
  const temporary = `${file}.${(yield* Random.nextInt).toString(36)}.tmp`;
  yield* Effect.gen(function* () {
    yield* fs.writeFileString(temporary, content, { flag: "wx", mode: 0o600 });
    yield* fs.rename(temporary, file);
  }).pipe(Effect.ensuring(fs.remove(temporary, { force: true }).pipe(Effect.ignore)));
});

const yaml = (value: object) => stringifyYaml(value, { indent: 4 });

/**
 * Writes the gh profile in the plain-file form `gh auth login --insecure-storage` leaves: an
 * access token as `oauth_token`, a pair as gh's `refreshable_oauth_token` record.
 */
export const writeGhProfile = Effect.fn("ForgeProfiles.writeGh")(function* (
  profile: ForgeProfile,
  account: GhProfileAccount,
  credential: ForgeProfileCredential,
) {
  const path = yield* Path.Path;
  yield* prepareForgeProfile(profile);
  yield* writePrivateFile(
    path.join(profile.gh, "config.yml"),
    yaml({ version: "1", git_protocol: "https", prompt: "disabled", telemetry: "disabled" }),
  );
  const user =
    credential.kind === "access"
      ? { oauth_token: credential.accessToken }
      : {
          refreshable_oauth_token: {
            access_token: credential.accessToken,
            refresh_token: credential.refreshToken,
            expires_at: credential.expiresAt,
            ...(credential.refreshExpiresAt === undefined
              ? {}
              : { refresh_token_expires_at: credential.refreshExpiresAt }),
          },
        };
  yield* writePrivateFile(
    path.join(profile.gh, "hosts.yml"),
    yaml({
      [account.host]: {
        git_protocol: "https",
        user: account.login,
        ...(credential.kind === "access" ? { oauth_token: credential.accessToken } : {}),
        users: { [account.login]: user },
      },
    }),
  );
});

/**
 * Writes the glab profile with the token in the file and no keyring. A pair adds the refresh
 * token and the OAuth client glab refreshes it with.
 */
export const writeGlabProfile = Effect.fn("ForgeProfiles.writeGlab")(function* (
  profile: ForgeProfile,
  account: GlabProfileAccount,
  credential: ForgeProfileCredential,
) {
  const path = yield* Path.Path;
  yield* prepareForgeProfile(profile);
  const oauth = account.oauth !== undefined || credential.kind === "pair";
  const host = {
    api_host: account.apiHost ?? account.host,
    api_protocol: account.apiProtocol ?? "https",
    git_protocol: "https",
    user: account.login,
    token: credential.accessToken,
    ...(oauth ? { is_oauth2: "true" } : {}),
    ...(oauth && credential.expiresAt !== undefined
      ? { oauth2_expiry_date: credential.expiresAt }
      : {}),
    ...(credential.kind === "pair"
      ? {
          oauth2_refresh_token: credential.refreshToken,
          ...(account.oauth?.issuingClientId === undefined
            ? {}
            : { oauth2_issuing_client_id: account.oauth.issuingClientId }),
          ...(account.oauth?.clientId === undefined ? {} : { client_id: account.oauth.clientId }),
        }
      : {}),
  };
  yield* writePrivateFile(
    path.join(profile.glab, "config.yml"),
    yaml({
      check_update: "false",
      telemetry: "false",
      no_prompt: "true",
      display_hyperlinks: "false",
      hosts: { [account.host]: host },
    }),
  );
});

/**
 * Whose login a forge call acts as on `host`: the bound account's profile; this machine's own
 * login, when nothing is bound and the user allows it; or else the empty no-login profile.
 */
type VerifiedLogin = { readonly login: string; readonly token: Redacted.Redacted<string> };
export type ForgeBinding =
  | {
      readonly kind: "account";
      readonly host: string;
      readonly accountId: AccountId;
      readonly profile: ForgeProfile;
      /** Whether this machine's own login is allowed, for a caller that cannot use the profile. */
      readonly ownLogin: boolean;
      readonly verifiedLogin?: VerifiedLogin;
    }
  | { readonly kind: "own"; readonly host: string }
  | {
      readonly kind: "none";
      readonly blocked?: true;
      readonly detail?: string;
      readonly host: string;
      readonly profile: ForgeProfile;
    };

/** A null tool means reset inherited Git helpers without installing a replacement. */
export type ForgeBoundHost =
  | {
      readonly host: string;
      readonly tool: null;
      readonly blockedTool?: ManagedCliTool;
      readonly accountId: null;
      readonly profile: ForgeProfile;
    }
  | {
      readonly host: string;
      readonly tool: ManagedCliTool;
      readonly accountId: AccountId;
      readonly profile: ForgeProfile;
    };

export interface ForgeBindInput {
  /** glab expands :fullpath from its preferred remote, which can differ from the registry's origin. */
  readonly checkoutRemote?: boolean;
  /** The checkout the call works in: its project's override, and its remotes' host. */
  readonly cwd?: string | undefined;
  /** The host the call names; with none, the checkout's remote, else the client's default. */
  readonly host?: string | null | undefined;
  /** The project, when the caller knows it; otherwise found from `cwd`. */
  readonly projectId?: ProjectId | undefined;
}

/** Which forge account's profile a managed `gh` or `glab` call, or a git helper, uses. */
export class ForgeProfiles extends Context.Service<
  ForgeProfiles,
  {
    readonly originHome?: (cwd: string) => Effect.Effect<string | null | undefined>;
    readonly remoteProject?: (cwd: string) => Effect.Effect<ProjectId | undefined | null>;
    readonly projectOf?: (cwd: string) => Effect.Effect<ProjectId | undefined | null>;
    readonly bind: (tool: ManagedCliTool, input: ForgeBindInput) => Effect.Effect<ForgeBinding>;
    /** Includes paused and unavailable assignments so Git never inherits a login for those hosts. */
    readonly boundHosts: (input: {
      readonly cwd?: string | undefined;
      readonly projectId?: ProjectId | undefined;
    }) => Effect.Effect<ReadonlyArray<ForgeBoundHost>>;
  }
>()("noli/forge/ForgeProfiles") {}

const HOST_VARIABLES: Record<ManagedCliTool, string> = { gh: "GH_HOST", glab: "GITLAB_HOST" };

/** The host each client picks when nothing names one. */
export const DEFAULT_FORGE_HOSTS: Record<ManagedCliTool, string> = {
  gh: "github.com",
  glab: "gitlab.com",
};

const bareHost = (value: string) =>
  forgeAuthority(
    value
      .trim()
      .toLowerCase()
      .replace(/^[a-z][a-z0-9+.-]*:\/\//, "")
      .replace(/\/.*$/, ""),
  ) || null;

/**
 * The host a run names: `--hostname`, a `HOST/OWNER/REPO` repository, or the client's host
 * variable. Null when it names none and the client would pick one from the checkout's remotes.
 */
export const forgeRunHost = (
  tool: ManagedCliTool,
  input: Pick<SourceControlProcessInput, "args" | "env">,
): string | null => {
  const { args } = input;
  if (tool === "glab" && args[0] === "mr" && (args[1] === "checkout" || args[1] === "view")) {
    const reference = args.at(-1);
    if (reference && /^https?:\/\//i.test(reference) && URL.canParse(reference))
      return new URL(reference).host.toLowerCase();
  }
  for (let index = 0; index < args.length; index++) {
    const arg = args[index]!;
    const next = args[index + 1];
    if (arg === "--hostname" && next !== undefined) return bareHost(next);
    if (arg.startsWith("--hostname=")) return bareHost(arg.slice("--hostname=".length));
    // GitLab repository paths can contain arbitrarily many subgroups.
    if (
      tool === "gh" &&
      (arg === "--repo" || arg === "-R") &&
      next !== undefined &&
      next.split("/").length >= 3
    ) {
      return bareHost(next);
    }
  }
  const named = input.env?.[HOST_VARIABLES[tool]];
  return named === undefined ? null : bareHost(named);
};

/**
 * The host of a git remote URL: `https://host[:port]/…`, `ssh://[user@]host[:port]/…` (the SSH
 * port is not the forge's) or scp-like `[user@]host:path`. Null for local paths.
 */
export const remoteUrlHost = (url: string): string | null => {
  const trimmed = url.trim();
  const withScheme = /^([a-z][a-z0-9+.-]*):\/\/(?:[^@/]*@)?([^/?#]+)/i.exec(trimmed);
  if (withScheme !== null) {
    const protocol = withScheme[1]!.toLowerCase();
    const authority = withScheme[2]!.toLowerCase();
    if (protocol === "file") return null;
    return protocol === "http" || protocol === "https"
      ? (parseGitRemoteHost(trimmed)?.host ?? null)
      : authority.replace(/:\d+$/, "");
  }
  // A one-letter "host" is a Windows drive, which git reads as a local path.
  const scpLike = /^(?:[^@/:]+@)?([^/:\\]{2,}):(?!\/\/)/.exec(trimmed);
  return scpLike === null ? null : scpLike[1]!.toLowerCase();
};

// The remotes gh and glab look at first when a checkout has several.
const PREFERRED_REMOTES: Record<ManagedCliTool, ReadonlyArray<string>> = {
  gh: ["upstream", "github", "origin"],
  glab: ["upstream", "gitlab", "origin"],
};

/**
 * The host a checkout's remotes point at, from `git config --get-regexp` output: the client's
 * preferred remote names first, then the rest in config order.
 */
export const checkoutRemoteHost = (
  tool: ManagedCliTool,
  remoteUrls: string,
  excluded: ReadonlySet<string> = new Set(),
): string | null => {
  const other = tool === "gh" ? "gitlab.com" : "github.com";
  const remotes: Array<{ readonly name: string; readonly host: string }> = [];
  for (const line of remoteUrls.split("\n")) {
    const match = /^remote\.(.+)\.url\s+(.+)$/.exec(line.trim());
    const remoteHost = match === null ? null : remoteUrlHost(match[2]!);
    const host = remoteHost ? gitLabWebHost(remoteHost) : null;
    if (match !== null && host !== null && host !== other && !excluded.has(host))
      remotes.push({ name: match[1]!, host });
  }
  for (const name of PREFERRED_REMOTES[tool]) {
    const preferred = remotes.find((remote) => remote.name === name);
    if (preferred !== undefined) return preferred.host;
  }
  return remotes[0]?.host ?? null;
};

/** Read-only git queries: no hooks, no fsmonitor, and no bare repository found by walking up. */
const GIT_QUERY_CONFIG = [
  "-c",
  "core.fsmonitor=false",
  "-c",
  "safe.bareRepository=explicit",
] as const;

/** Which active project, if any, has its workspace root at the first of `roots` that has one. */
export class ForgeProjectLookup extends Context.Service<
  ForgeProjectLookup,
  {
    readonly find: (roots: ReadonlyArray<string>) => Effect.Effect<ProjectId | undefined | null>;
  }
>()("noli/forge/ForgeProfiles/ForgeProjectLookup") {}

// Stop at the Git boundary. A linked worktree mirrors nested projects from
// the main checkout, even when its own root has no registered owner.
export function checkoutRoots(path: Path.Path, cwd: string, top?: string, common?: string) {
  const roots: string[] = [];
  const main = common && path.basename(common) === ".git" ? path.dirname(common) : undefined;
  const mirrored = top && main && main !== top ? main : undefined;
  for (let current = path.resolve(cwd); ; current = path.dirname(current)) {
    roots.push(current);
    if (top && !isSameOrInsideProjectPath(top, current)) {
      roots.push(top);
      if (main) roots.push(main);
      break;
    }
    if (top && mirrored) roots.push(path.resolve(mirrored, path.relative(top, current)));
    if (current === top || current === path.dirname(current)) break;
  }
  return roots;
}

export function checkoutOwner(
  index: ReadonlyMap<string, ProjectId | null>,
  roots: readonly string[],
) {
  for (const root of roots) {
    const id = index.get(normalizeProjectPathForComparison(root));
    if (id !== undefined) return id;
  }
  return undefined;
}

export const layerProjectLookup = Layer.effect(
  ForgeProjectLookup,
  Effect.gen(function* () {
    const projects = yield* ProjectStore.ProjectStoreV2;
    return ForgeProjectLookup.of({
      find: Effect.fn("ForgeProjectLookup.find")(function* (roots) {
        const index = yield* projects.checkoutOwners.pipe(Effect.orElseSucceed(() => null));
        return index ? checkoutOwner(index, roots) : null;
      }),
    });
  }),
);

/** For layers built without projects: no checkout belongs to one. */
export const layerProjectLookupNone = Layer.succeed(
  ForgeProjectLookup,
  ForgeProjectLookup.of({
    find: Effect.fn("ForgeProjectLookup.find")(function* () {
      return yield* Effect.undefined;
    }),
  }),
);

export const layerWithAccess = (
  canUse: (
    id: AccountId,
    tool: ManagedCliTool,
    host: string,
  ) => Effect.Effect<boolean | VerifiedLogin>,
  otherHosts?: (tool: ManagedCliTool) => Effect.Effect<ReadonlySet<string>>,
  unavailable?: (id: AccountId) => Effect.Effect<string>,
) =>
  Layer.effect(
    ForgeProfiles,
    Effect.gen(function* () {
      const settings = yield* ServerSettingsService;
      const { credentialEpoch } = yield* settings.credentialState;
      const config = yield* ServerConfig;
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const processes = yield* ProcessRunner.ProcessRunner;
      const projects = yield* ForgeProjectLookup;
      const noLogin = forgeNoLoginProfile(path, config.stateDir);
      // A regular file in place of the config directory prevents a blocked CLI from
      // persisting a login that a later session could pick up.
      const disabled = path.join(noLogin.root, "disabled");
      const blockedProfile = { ...noLogin, gh: disabled, glab: disabled };
      const prepareNoLogin = yield* Effect.cached(
        prepareForgeProfile(noLogin).pipe(
          Effect.andThen(fs.writeFileString(disabled, "", { mode: 0o600, flag: "wx" })),
          Effect.provideService(FileSystem.FileSystem, fs),
          Effect.provideService(Path.Path, path),
          Effect.ignore,
        ),
      );

      const git = (cwd: string, args: ReadonlyArray<string>) =>
        processes
          .run({
            command: "git",
            args: [...GIT_QUERY_CONFIG, ...args],
            cwd,
            timeout: "5 seconds",
            maxOutputBytes: 64 * 1024,
            env: { GIT_DIR: undefined, GIT_WORK_TREE: undefined, LANGUAGE: "C", LC_ALL: "C" },
          })
          .pipe(
            Effect.map((output) =>
              output.code === 0
                ? output.stdout
                : output.stderr.startsWith("fatal: not a git repository")
                  ? ""
                  : null,
            ),
            Effect.orElseSucceed(() => null),
          );

      const currentSettings: Effect.Effect<ServerSettings | null> =
        settings.credentialSettings.pipe(Effect.orElseSucceed(() => null));

      // The checkout's own root and its main worktree's, so a thread worktree finds its project.
      const readRoots = Effect.fn("ForgeProfiles.readRoots")(function* (cwd: string) {
        const output = yield* git(cwd, [
          "rev-parse",
          "--path-format=absolute",
          "--show-toplevel",
          "--git-common-dir",
        ]);
        if (output === null) return null;
        const [topLevel, commonDir] = output.split("\n").map((line) => line.trim());
        return checkoutRoots(path, cwd, topLevel, commonDir);
      });
      const roots = yield* Cache.makeWith(readRoots, {
        capacity: 256,
        timeToLive: (exit) =>
          Exit.isSuccess(exit) && exit.value !== null ? "5 seconds" : "0 seconds",
      });
      const projectOf = Effect.fn("ForgeProfiles.projectOf")(function* (cwd: string) {
        const owner = yield* repositoryOwner;
        if (owner) return owner.id;
        const known = yield* checkoutProject;
        if (known !== undefined) return known;
        const candidates = yield* Cache.get(roots, cwd);
        return candidates === null ? null : yield* projects.find(candidates);
      });

      const pins = makeAssignmentIndex();
      const projectFor = (
        current: ServerSettings,
        input: Pick<ForgeBindInput, "cwd" | "projectId">,
        host?: string,
      ): Effect.Effect<ProjectId | undefined | null> =>
        input.projectId !== undefined
          ? Effect.succeed(input.projectId)
          : !pins(current).hasForge(host)
            ? Effect.undefined
            : input.cwd === undefined
              ? checkoutProject
              : projectOf(input.cwd);

      const signedIn = (profile: ForgeProfile, tool: ManagedCliTool, id: AccountId, host: string) =>
        canUse(id, tool, host).pipe(
          Effect.flatMap((allowed) =>
            allowed
              ? fs
                  .exists(forgeProfileConfigFile(path, profile, tool))
                  .pipe(Effect.map((exists) => (exists ? allowed : false)))
              : Effect.succeed(false),
          ),
          Effect.orElseSucceed(() => false),
        );

      const bind = Effect.fn("ForgeProfiles.bind")(function* (
        tool: ManagedCliTool,
        input: ForgeBindInput,
      ) {
        const current = yield* currentSettings;
        const scope = yield* checkoutProfile;
        const kind = tool === "gh" ? "github" : "gitlab";
        const destination =
          input.host ?? (!input.checkoutRemote && scope?.kind === kind ? scope.host : undefined);
        const authority = destination ? bareHost(destination) : null;
        const named = authority && tool === "glab" ? gitLabWebHost(authority) : authority;
        const fromRemote =
          named === null && input.cwd !== undefined && !(yield* repositoryOwner)
            ? checkoutRemoteHost(
                tool,
                (yield* git(input.cwd, ["config", "--get-regexp", "^remote\\..*\\.url$"])) ?? "",
                otherHosts ? yield* otherHosts(tool) : undefined,
              )
            : null;
        const remembered = fromRemote && current?.forgeHostTools?.[fromRemote];
        const host =
          named ??
          (remembered && remembered !== tool ? null : fromRemote) ??
          DEFAULT_FORGE_HOSTS[tool];
        if (input.checkoutRemote && (!fromRemote || (remembered && remembered !== tool))) {
          yield* prepareNoLogin;
          return {
            kind: "none",
            blocked: true,
            host,
            profile: blockedProfile,
            detail: "Could not identify the GitLab destination. Check the checkout’s Git remotes.",
          } satisfies ForgeBinding;
        }
        if (!current) {
          const revision = yield* writeRevision;
          yield* prepareNoLogin;
          return {
            kind: "none",
            blocked: true,
            detail:
              revision !== undefined && credentialEpoch(yield* writeProvider) > revision
                ? "Source control credentials changed. Review the selected account and retry."
                : blockedMessages.settings!,
            host,
            profile: blockedProfile,
          } satisfies ForgeBinding;
        }
        const projectId =
          scope?.kind === kind && "projectId" in scope && pins(current).hasForge(host)
            ? scope.projectId
            : yield* projectFor(current, input, host);
        const selection = resolveAccount(current, { kind, host, projectId });
        if (selection.source === "blocked") {
          yield* prepareNoLogin;
          return {
            kind: "none",
            blocked: true,
            detail: projectId === null ? blockedMessages.project! : blockedMessages.paused!,
            host,
            profile: blockedProfile,
          } satisfies ForgeBinding;
        }
        const accountId = selection.source === "forge" ? selection.id : undefined;
        if (accountId !== undefined) {
          const profile = forgeProfile(path, config.stateDir, accountId);
          const verified = yield* signedIn(profile, tool, accountId, host);
          if (verified) {
            return {
              kind: "account",
              host,
              accountId,
              profile,
              ownLogin: current.useOwnForgeLogin,
              ...(typeof verified === "object" ? { verifiedLogin: verified } : {}),
            } satisfies ForgeBinding;
          }
        }
        if (selection.source === "machine") return { kind: "own", host } satisfies ForgeBinding;
        yield* prepareNoLogin;
        return {
          kind: "none",
          ...(accountId !== undefined
            ? {
                blocked: true as const,
                ...(unavailable ? { detail: yield* unavailable(accountId) } : {}),
              }
            : {}),
          host,
          profile: accountId === undefined ? noLogin : blockedProfile,
        } satisfies ForgeBinding;
      });

      const boundHosts = Effect.fn("ForgeProfiles.boundHosts")(function* (input: {
        readonly cwd?: string | undefined;
        readonly projectId?: ProjectId | undefined;
      }) {
        const current = yield* currentSettings;
        // No destination is safe to inherit credentials for when even the host list is unknown.
        if (!current)
          return [
            { host: "", tool: null, accountId: null, profile: blockedProfile },
          ] satisfies ForgeBoundHost[];
        const projectId = yield* projectFor(current, input);
        const hosts = new Set(
          [
            ...(projectId === null
              ? Object.values(current.projectSettingsOverrides).flatMap((o) =>
                  Object.keys(o.forgeHostAccounts ?? {}),
                )
              : []),
            ...Object.keys(current.forgeHostAccounts),
            ...Object.keys(current.localForgeHostAccounts ?? {}),
            ...Object.keys(current.pausedForgeHosts),
            ...Object.keys(
              (projectId == null
                ? undefined
                : current.projectSettingsOverrides[projectId]?.forgeHostAccounts) ?? {},
            ),
          ].map(forgeAuthority),
        );
        const bound: Array<ForgeBoundHost> = [];
        let githubHosts: ReadonlySet<string> | undefined;
        let gitlabHosts: ReadonlySet<string> | undefined;
        const blocked = Effect.fn("ForgeProfiles.blocked")(function* (host: string) {
          if (otherHosts && host !== DEFAULT_FORGE_HOSTS.gh && host !== DEFAULT_FORGE_HOSTS.glab) {
            githubHosts ??= yield* otherHosts("glab");
            gitlabHosts ??= yield* otherHosts("gh");
          }
          const github = host === DEFAULT_FORGE_HOSTS.gh || githubHosts?.has(host) === true;
          const gitlab = host === DEFAULT_FORGE_HOSTS.glab || gitlabHosts?.has(host) === true;
          const blockedTool =
            github && gitlab
              ? undefined
              : github
                ? ("gh" as const)
                : gitlab
                  ? ("glab" as const)
                  : current.forgeHostTools?.[host];
          return {
            host,
            tool: null,
            accountId: null,
            profile: blockedProfile,
            ...(blockedTool ? { blockedTool } : {}),
          };
        });
        for (const host of hosts) {
          const selection = resolveAccount(current, {
            kind: "forge",
            host,
            projectId: projectId === null && !pins(current).hasForge(host) ? undefined : projectId,
          });
          if (selection.source === "machine" || selection.source === "none") continue;
          if (selection.source === "forge") {
            const accountId = selection.id;
            const profile = forgeProfile(path, config.stateDir, accountId);
            const tool = (yield* signedIn(profile, "gh", accountId, host))
              ? "gh"
              : (yield* signedIn(profile, "glab", accountId, host))
                ? "glab"
                : null;
            if (tool) {
              bound.push({ host, tool, profile, accountId });
              continue;
            }
          }
          bound.push(yield* blocked(host));
        }
        return bound;
      });

      const originHome = Effect.fn("ForgeProfiles.originHome")(function* (cwd: string) {
        const current = yield* settings.credentialSettings.pipe(Effect.orElseSucceed(() => null));
        if (!current) return null;
        const kind = "cursor-origin";
        const projectId = pins(current).local.has(kind) ? yield* projectOf(cwd) : undefined;
        const selection = resolveAccount(current, { kind, projectId });
        if (selection.source === "machine") return undefined;
        return selection.source === "profile"
          ? (profileHome(path, config.stateDir, selection.id) ?? null)
          : null;
      });
      const remoteProject = (cwd: string) =>
        Effect.flatMap(currentSettings, (current) =>
          current ? projectFor(current, { cwd }) : Effect.succeed(null),
        );
      return ForgeProfiles.of({ bind, boundHosts, projectOf, originHome, remoteProject });
    }),
  ).pipe(Layer.provide(ProcessRunner.layer));

class LoginKey extends Data.Class<{
  readonly id: AccountId;
  readonly kind: "github" | "gitlab";
  readonly generation: number;
}> {}
export const layer = Layer.unwrap(
  Effect.gen(function* () {
    const accounts = yield* AccountStore;
    const vault = yield* ServerSecretStore;
    const credentials = yield* Cache.makeWith(
      (key: LoginKey) =>
        readForgeCredential(key.id, key.kind).pipe(Effect.provideService(ServerSecretStore, vault)),
      {
        capacity: 64,
        timeToLive: (exit) =>
          Exit.isSuccess(exit) && Option.isSome(exit.value) ? "30 seconds" : "0 seconds",
      },
    );
    return layerWithAccess(
      Effect.fn("ForgeProfiles.canUse")(
        function* (id: AccountId, tool: ManagedCliTool, host: string) {
          const account = (yield* accounts.list).find((a) => a.id === id);
          const kind = tool === "gh" ? "github" : "gitlab";
          if (
            !account?.enabled ||
            account.state !== "ready" ||
            account.awaitingFleetCredential ||
            account.kind !== kind ||
            bareHost(account.identity.host ?? DEFAULT_FORGE_HOSTS[tool]) !== host
          )
            return false;
          const record = yield* Cache.get(
            credentials,
            new LoginKey({ id, kind, generation: account.credentialGeneration }),
          );
          return Option.isSome(record) &&
            bareHost(record.value.account.host) === host &&
            (!account.identity.login || record.value.account.login === account.identity.login)
            ? {
                login: record.value.account.login,
                token: Redacted.make(record.value.data.accessToken),
              }
            : false;
        },
        Effect.orElseSucceed(() => false),
      ),
      (tool) =>
        accounts.list.pipe(
          Effect.map(
            (rows) =>
              new Set(
                rows.flatMap((account) => {
                  const other = tool === "gh" ? "gitlab" : "github";
                  const host = account.identity.host && bareHost(account.identity.host);
                  return account.kind === other && host ? [host] : [];
                }),
              ),
          ),
          Effect.orElseSucceed(() => new Set<string>()),
        ),
      (id) =>
        accounts.list.pipe(
          Effect.map((rows) => {
            const a = rows.find((entry) => entry.id === id);
            if (!a || a.state === "withdrawn") return blockedMessages.unavailable!;
            if (a.awaitingFleetCredential) return blockedMessages.waiting!;
            if (!a.enabled || a.state === "disabled") return blockedMessages.disabled!;
            return blockedMessages.signin!;
          }),
          Effect.orElseSucceed(() => blockedMessages.unavailable!),
        ),
    );
  }),
);
