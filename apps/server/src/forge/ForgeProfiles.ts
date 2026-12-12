/**
 * Private `gh` and `glab` profiles, one per forge account (port plan §7.2), and the environment a
 * managed run of either client gets.
 */
import type { AccountId, ServerSettings } from "@noli/contracts";
import type { ManagedCliTool } from "@noli/source-control-core/server/ManagedCli";
import type { SourceControlProcessInput } from "@noli/source-control-core/server/SourceControlHost";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Random from "effect/Random";
import { stringify as stringifyYaml } from "yaml";

import { ServerConfig } from "../config.ts";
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
const CLIENT_SWITCHES: Record<ManagedCliTool, Readonly<Record<string, string>>> = {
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
  const directories = homeDirectories(path, profile.home);
  Object.assign(env, {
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

/** Which forge account's profile a managed `gh` or `glab` run uses. */
export class ForgeProfiles extends Context.Service<
  ForgeProfiles,
  {
    /** Null runs the client on this machine's own login, as before forge accounts. */
    readonly select: (
      tool: ManagedCliTool,
      input: SourceControlProcessInput,
    ) => Effect.Effect<ForgeProfile | null>;
  }
>()("noli/forge/ForgeProfiles") {}

const HOST_VARIABLES: Record<ManagedCliTool, string> = { gh: "GH_HOST", glab: "GITLAB_HOST" };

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
 * The forge account a run on `host` acts as: the host's default. A project's own binding goes
 * ahead of it once projects can name one (port plan §7.9).
 */
export const boundForgeAccount = (
  settings: Pick<ServerSettings, "forgeHostAccounts">,
  host: string,
): AccountId | undefined =>
  Object.hasOwn(settings.forgeHostAccounts, host) ? settings.forgeHostAccounts[host] : undefined;

/**
 * A run whose host is bound to a signed-in forge account gets that account's profile. Every other
 * run, and every run that names no host, keeps this machine's own login.
 */
export const layer = Layer.effect(
  ForgeProfiles,
  Effect.gen(function* () {
    const settings = yield* ServerSettingsService;
    const config = yield* ServerConfig;
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    return ForgeProfiles.of({
      select: Effect.fn("ForgeProfiles.select")(function* (tool, input) {
        const host = forgeRunHost(tool, input);
        if (host === null) return null;
        const current = yield* settings.getSettings.pipe(Effect.option);
        if (Option.isNone(current)) return null;
        const accountId = boundForgeAccount(current.value, host);
        if (accountId === undefined) return null;
        const profile = forgeProfile(path, config.stateDir, accountId);
        const signedIn = yield* fs
          .exists(forgeProfileConfigFile(path, profile, tool))
          .pipe(Effect.orElseSucceed(() => false));
        return signedIn ? profile : null;
      }),
    });
  }),
);
