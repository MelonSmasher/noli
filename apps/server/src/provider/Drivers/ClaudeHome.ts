import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";

import { stripAppImageRuntimeEnv } from "@noli/shared/appImageRuntimeEnv";
import {
  CLAUDE_MANAGED_ENVIRONMENT,
  type ClaudeRuntimeSettings,
} from "../../managedTools/managedExecutable.ts";
import * as HostProcess from "@noli/shared/HostProcess";

import { parseGitfileTarget } from "../../project/worktreeContainer.ts";
import { scrubHarnessEnvironment } from "../harnessEnvironment.ts";
import { readClaudeSettingsEnv } from "./ClaudeSkills.ts";

const quotePath = Schema.encodeSync(Schema.fromJsonString(Schema.String));

/** Points Claude Code at Noli's home; HOME stays, so nothing else it starts moves. */
export const makeClaudeEnvironment = (
  config: Pick<ClaudeRuntimeSettings, "homePath">,
  baseEnv: NodeJS.ProcessEnv,
): NodeJS.ProcessEnv => ({ ...baseEnv, CLAUDE_CONFIG_DIR: config.homePath });

/**
 * Base env for the Claude processes Noli runs, before `makeClaudeEnvironment`.
 * Claude Code reads its entrypoint from the process env, not its settings `env`, so Noli applies that override itself.
 */
export const mergeClaudeProcessEnvironment = Effect.fn("mergeClaudeProcessEnvironment")(function* (
  config: Pick<ClaudeRuntimeSettings, "homePath" | "enabled">,
  hostEnvironment: NodeJS.ProcessEnv,
  /** An API-key account's key, from the vault. */
  apiKey?: string,
) {
  // Commands Claude runs inherit this env; the AppImage mount's libraries would shadow the system's.
  // Ambient Anthropic and Claude variables would move it off Noli's account, endpoint or home, or
  // make it part of a Claude Code session that launched Noli.
  const baseEnvironment: NodeJS.ProcessEnv = {
    ...scrubHarnessEnvironment("claude", stripAppImageRuntimeEnv(hostEnvironment)),
    CLAUDE_CODE_ENTRYPOINT: "noli-code",
  };
  // The desktop runs the server as Node through Electron. Commands Claude runs inherit its env, so
  // an Electron app they start (Noli itself, VS Code) would run as Node and exit.
  delete baseEnvironment.ELECTRON_RUN_AS_NODE;
  const environment: NodeJS.ProcessEnv = {
    ...baseEnvironment,
    ...CLAUDE_MANAGED_ENVIRONMENT,
    // Every Claude account shares one home, so its settings.json cannot carry one account's
    // apiKeyHelper: the key goes in the environment, after the scrub removed the host's.
    ...(apiKey === undefined ? {} : { ANTHROPIC_API_KEY: apiKey }),
  };
  // A turned-off Claude never runs, so its settings stay unread.
  if (!config.enabled) return environment;
  const settingsEntrypoint = (yield* readClaudeSettingsEnv(config, environment))
    .CLAUDE_CODE_ENTRYPOINT;
  return settingsEntrypoint
    ? { ...environment, CLAUDE_CODE_ENTRYPOINT: settingsEntrypoint }
    : environment;
});

/** managed-mcp.json excludes other MCP config and forbids --strict-mcp-config; omit the flag when present. */
export const hasClaudeManagedMcpConfig = Effect.fn("hasClaudeManagedMcpConfig")(function* () {
  const fileSystem = yield* FileSystem.FileSystem;
  const platform = yield* HostProcess.Platform;
  const managedMcpConfigPath =
    platform === "darwin"
      ? "/Library/Application Support/ClaudeCode/managed-mcp.json"
      : platform === "win32"
        ? "C:\\Program Files\\ClaudeCode\\managed-mcp.json"
        : "/etc/claude-code/managed-mcp.json";
  return yield* fileSystem.exists(managedMcpConfigPath).pipe(Effect.orElseSucceed(() => false));
});

// A worktree's .git file points at <main>/.git/worktrees/<name>, whose commondir leads back to
// <main>/.git. A bare repository has no main checkout, so its worktree keeps its own file.
// Untraced because claudeLocalSettingsDirectory already owns the span.
const mainCheckoutRoot = Effect.fnUntraced(function* (checkout: string) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  return yield* fileSystem.readFileString(path.join(checkout, ".git")).pipe(
    Effect.flatMap((pointer) => {
      const gitDir = parseGitfileTarget(pointer);
      if (gitDir === undefined) return Effect.succeed(checkout);
      const worktreeGitDir = path.resolve(checkout, gitDir);
      return fileSystem.readFileString(path.join(worktreeGitDir, "commondir")).pipe(
        Effect.map((commonDir) => {
          const common = path.resolve(worktreeGitDir, commonDir.trim());
          return path.basename(common) === ".git" ? path.dirname(common) : checkout;
        }),
      );
    }),
    Effect.orElseSucceed(() => checkout),
  );
});

// Claude Code keeps .claude/settings.local.json at the repository root, or in cwd outside a
// repository, on Windows, or when the root is home. Its owner check is skipped, so callers must
// stay safe when Claude Code ignores the root file.
export const claudeLocalSettingsDirectory = Effect.fn("claudeLocalSettingsDirectory")(function* (
  cwd: string,
) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  if ((yield* HostProcess.Platform) === "win32") return cwd;
  for (let directory = cwd; ; directory = path.dirname(directory)) {
    const isCheckout = yield* fileSystem
      .exists(path.join(directory, ".git"))
      .pipe(Effect.orElseSucceed(() => false));
    if (isCheckout) {
      const root = yield* mainCheckoutRoot(directory);
      return root === (yield* HostProcess.HomeDirectory) ? cwd : root;
    }
    if (path.dirname(directory) === directory) return cwd;
  }
});

/** Every Claude instance shares Noli's one home, so any account resumes any session. */
export const makeClaudeContinuationGroupKey = Effect.fn("makeClaudeContinuationGroupKey")(
  function* (
    config: Pick<ClaudeRuntimeSettings, "homePath">,
  ): Effect.fn.Return<string, never, FileSystem.FileSystem> {
    const fileSystem = yield* FileSystem.FileSystem;
    // Only the key uses the real path: the spawn keeps the literal path, which names the Keychain login.
    const canonicalHomePath = yield* fileSystem
      .realPath(config.homePath)
      .pipe(Effect.orElseSucceed(() => config.homePath));
    return `claude:home:${canonicalHomePath}`;
  },
);

export const makeClaudeCapabilitiesCacheKey = (
  config: Pick<ClaudeRuntimeSettings, "binaryPath" | "homePath">,
  cwd?: string,
) => `${config.binaryPath}\0${config.homePath}\0${cwd ?? ""}`;

/** Names Noli's home in the login command, so a terminal sign-in lands where Claude reads it. */
export const claudeSignedOutMessage = (input: {
  readonly configDir: string;
  readonly cwd: string;
}): string =>
  `Claude could not authenticate. Sign in to Claude Code in this provider's settings, or run \`claude auth login\` on this environment's machine from ${quotePath(input.cwd)}, with CLAUDE_CONFIG_DIR set to ${quotePath(input.configDir)}, then start a new thread. For API-key authentication, check this instance's configured credentials.`;
