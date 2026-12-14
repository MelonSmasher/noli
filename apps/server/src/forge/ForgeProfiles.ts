/**
 * Private `gh` and `glab` profiles, one per forge account (port plan §7.2), and the environment a
 * managed run of either client gets.
 */
import {
  type AccountId,
  DEFAULT_SERVER_SETTINGS,
  type ProjectId,
  type ServerSettings,
} from "@noli/contracts";
import type { ManagedCliTool } from "@noli/source-control-core/server/ManagedCli";
import type { SourceControlProcessInput } from "@noli/source-control-core/server/SourceControlHost";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Random from "effect/Random";
import { stringify as stringifyYaml } from "yaml";

import { ServerConfig } from "../config.ts";
import * as ProjectStore from "../orchestration-v2/ProjectStore.ts";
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
  yield* fs.chmod(profile.root, 0o700);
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
export type ForgeBinding =
  | {
      readonly kind: "account";
      readonly host: string;
      readonly accountId: AccountId;
      readonly profile: ForgeProfile;
      /** Whether this machine's own login is allowed, for a caller that cannot use the profile. */
      readonly ownLogin: boolean;
    }
  | { readonly kind: "own"; readonly host: string }
  | { readonly kind: "none"; readonly host: string; readonly profile: ForgeProfile };

/** A host bound to a signed-in account, with the client that account signs in through. */
export interface ForgeBoundHost {
  readonly host: string;
  readonly tool: ManagedCliTool;
  readonly accountId: AccountId;
  readonly profile: ForgeProfile;
}

export interface ForgeBindInput {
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
    readonly bind: (tool: ManagedCliTool, input: ForgeBindInput) => Effect.Effect<ForgeBinding>;
    /** Every host bound for the checkout's project (or the environment) to a signed-in account. */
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
  value
    .trim()
    .toLowerCase()
    .replace(/^[a-z][a-z0-9+.-]*:\/\//, "")
    .replace(/\/.*$/, "") || null;

/**
 * The host a run names: `--hostname`, a `HOST/OWNER/REPO` repository, or the client's host
 * variable. Null when it names none and the client would pick one from the checkout's remotes.
 */
export const forgeRunHost = (
  tool: ManagedCliTool,
  input: Pick<SourceControlProcessInput, "args" | "env">,
): string | null => {
  const { args } = input;
  for (let index = 0; index < args.length; index++) {
    const arg = args[index]!;
    const next = args[index + 1];
    if (arg === "--hostname" && next !== undefined) return bareHost(next);
    if (arg.startsWith("--hostname=")) return bareHost(arg.slice("--hostname=".length));
    if ((arg === "--repo" || arg === "-R") && next !== undefined && next.split("/").length >= 3) {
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
    return protocol === "http" || protocol === "https" ? authority : authority.replace(/:\d+$/, "");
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
export const checkoutRemoteHost = (tool: ManagedCliTool, remoteUrls: string): string | null => {
  const remotes: Array<{ readonly name: string; readonly host: string }> = [];
  for (const line of remoteUrls.split("\n")) {
    const match = /^remote\.(.+)\.url\s+(.+)$/.exec(line.trim());
    const host = match === null ? null : remoteUrlHost(match[2]!);
    if (match !== null && host !== null) remotes.push({ name: match[1]!, host });
  }
  for (const name of PREFERRED_REMOTES[tool]) {
    const preferred = remotes.find((remote) => remote.name === name);
    if (preferred !== undefined) return preferred.host;
  }
  return remotes[0]?.host ?? null;
};

type BindingSettings = Pick<
  ServerSettings,
  "forgeHostAccounts" | "projectSettingsOverrides" | "useOwnForgeLogin"
>;

/** The forge account a call on `host` acts as: the project's own binding, else the host's. */
export const boundForgeAccount = (
  settings: Pick<ServerSettings, "forgeHostAccounts" | "projectSettingsOverrides">,
  host: string,
  projectId?: ProjectId,
): AccountId | undefined => {
  const project =
    projectId === undefined
      ? undefined
      : settings.projectSettingsOverrides[projectId]?.forgeHostAccounts;
  if (project !== undefined && Object.hasOwn(project, host)) return project[host];
  return Object.hasOwn(settings.forgeHostAccounts, host)
    ? settings.forgeHostAccounts[host]
    : undefined;
};

const hasProjectBindings = (settings: Pick<ServerSettings, "projectSettingsOverrides">) =>
  Object.values(settings.projectSettingsOverrides).some(
    (entry) => entry.forgeHostAccounts !== undefined && Object.keys(entry.forgeHostAccounts).length,
  );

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
    readonly find: (roots: ReadonlyArray<string>) => Effect.Effect<ProjectId | undefined>;
  }
>()("noli/forge/ForgeProfiles/ForgeProjectLookup") {}

export const layerProjectLookup = Layer.effect(
  ForgeProjectLookup,
  Effect.gen(function* () {
    const projects = yield* ProjectStore.ProjectStoreV2;
    return ForgeProjectLookup.of({
      find: Effect.fn("ForgeProjectLookup.find")(function* (roots) {
        const rows = yield* projects
          .list({ workspaceRoots: roots })
          .pipe(Effect.orElseSucceed(() => []));
        return roots
          .map((root) => rows.find((project) => project.workspaceRoot === root)?.projectId)
          .find((projectId) => projectId !== undefined);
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

export const layer = Layer.effect(
  ForgeProfiles,
  Effect.gen(function* () {
    const settings = yield* ServerSettingsService;
    const config = yield* ServerConfig;
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const processes = yield* ProcessRunner.ProcessRunner;
    const projects = yield* ForgeProjectLookup;
    const noLogin = forgeNoLoginProfile(path, config.stateDir);
    const prepareNoLogin = yield* Effect.cached(
      prepareForgeProfile(noLogin).pipe(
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
          env: { GIT_DIR: undefined, GIT_WORK_TREE: undefined, LANGUAGE: "C" },
        })
        .pipe(
          Effect.map((output) => (output.code === 0 ? output.stdout : "")),
          Effect.orElseSucceed(() => ""),
        );

    const currentSettings: Effect.Effect<BindingSettings> = settings.getSettings.pipe(
      Effect.orElseSucceed(() => DEFAULT_SERVER_SETTINGS),
    );

    // The checkout's own root and its main worktree's, so a thread worktree finds its project.
    const projectOf = Effect.fn("ForgeProfiles.projectOf")(function* (cwd: string) {
      const [topLevel, commonDir] = (yield* git(cwd, [
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-common-dir",
      ]))
        .split("\n")
        .map((line) => line.trim());
      return yield* projects.find([
        cwd,
        ...(topLevel ? [topLevel] : []),
        ...(commonDir && path.basename(commonDir) === ".git" ? [path.dirname(commonDir)] : []),
      ]);
    });

    const projectFor = (
      current: BindingSettings,
      input: Pick<ForgeBindInput, "cwd" | "projectId">,
    ): Effect.Effect<ProjectId | undefined> =>
      input.projectId !== undefined
        ? Effect.succeed(input.projectId)
        : input.cwd === undefined || !hasProjectBindings(current)
          ? Effect.undefined
          : projectOf(input.cwd);

    const signedIn = (profile: ForgeProfile, tool: ManagedCliTool) =>
      fs
        .exists(forgeProfileConfigFile(path, profile, tool))
        .pipe(Effect.orElseSucceed(() => false));

    const bind = Effect.fn("ForgeProfiles.bind")(function* (
      tool: ManagedCliTool,
      input: ForgeBindInput,
    ) {
      const current = yield* currentSettings;
      const named = input.host === undefined || input.host === null ? null : bareHost(input.host);
      const fromRemote =
        named === null && input.cwd !== undefined
          ? checkoutRemoteHost(
              tool,
              yield* git(input.cwd, ["config", "--get-regexp", "^remote\\..*\\.url$"]),
            )
          : null;
      const host = named ?? fromRemote ?? DEFAULT_FORGE_HOSTS[tool];
      const accountId = boundForgeAccount(current, host, yield* projectFor(current, input));
      if (accountId !== undefined) {
        const profile = forgeProfile(path, config.stateDir, accountId);
        if (yield* signedIn(profile, tool)) {
          return {
            kind: "account",
            host,
            accountId,
            profile,
            ownLogin: current.useOwnForgeLogin,
          } satisfies ForgeBinding;
        }
      }
      if (current.useOwnForgeLogin) return { kind: "own", host } satisfies ForgeBinding;
      yield* prepareNoLogin;
      return { kind: "none", host, profile: noLogin } satisfies ForgeBinding;
    });

    const boundHosts = Effect.fn("ForgeProfiles.boundHosts")(function* (input: {
      readonly cwd?: string | undefined;
      readonly projectId?: ProjectId | undefined;
    }) {
      const current = yield* currentSettings;
      const projectId = yield* projectFor(current, input);
      const hosts = new Set([
        ...Object.keys(current.forgeHostAccounts),
        ...Object.keys(
          (projectId === undefined
            ? undefined
            : current.projectSettingsOverrides[projectId]?.forgeHostAccounts) ?? {},
        ),
      ]);
      const bound: Array<ForgeBoundHost> = [];
      for (const host of hosts) {
        const accountId = boundForgeAccount(current, host, projectId);
        if (accountId === undefined) continue;
        const profile = forgeProfile(path, config.stateDir, accountId);
        for (const tool of ["gh", "glab"] as const) {
          if (yield* signedIn(profile, tool)) {
            bound.push({ host, tool, accountId, profile });
            break;
          }
        }
      }
      return bound;
    });

    return ForgeProfiles.of({ bind, boundHosts });
  }),
).pipe(Layer.provide(ProcessRunner.layer));
