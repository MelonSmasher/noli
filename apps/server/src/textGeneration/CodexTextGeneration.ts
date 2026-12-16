import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import { ChildProcess, ChildProcessSpawner } from "effect/process";

import {
  DEFAULT_TEXT_GENERATION_REASONING_EFFORT,
  type ModelSelection,
  type ServerProvider,
  TextGenerationError,
  type UsageTokenTotals,
} from "@noli/contracts";
import type { CodexRuntimeSettings } from "../managedTools/managedExecutable.ts";
import { resolveSpawnCommand } from "@noli/shared/shell";
import { compareSemverVersions, parseSemver } from "@noli/shared/semver";

import { resolveAttachmentPath } from "../attachmentStore.ts";
import * as ServerConfig from "../config.ts";
import { expandHomePath } from "@noli/provider-core/server/pathExpansion";
import {
  codexExecLaunchArgs,
  codexMcpListLaunchArgs,
  resolveCodexLaunchArgs,
} from "../provider/codexLaunchArgs.ts";
import {
  codexAppServerEnvironment,
  probeCodexCliVersion,
  withCodexAppServerClient,
} from "../provider/CodexProvider.ts";
import * as TextGenerationOperations from "@noli/provider-core/server/textGenerationOperations";
import {
  normalizeCliError,
  toJsonSchemaObject,
} from "@noli/provider-core/server/textGenerationUtils";
import {
  codexModelFamily,
  getModelSelectionStringOptionValue,
  readCustomModelEntries,
} from "@noli/shared/model";
import { getCodexServiceTierOptionValue } from "../codexModelOptions.ts";
import * as HostProcess from "@noli/shared/HostProcess";

const CODEX_TIMEOUT_MS = 180_000;
const CODEX_MCP_LIST_TIMEOUT_MS = 10_000;
// Plugins/apps add MCP servers; use trailing config overrides because --disable loses to user -c flags.
// Codex also reads the legacy connectors key for apps.
const CODEX_NO_PLUGIN_ARGS = [
  "--config",
  "features.connectors=false",
  "--config",
  "features.plugins=false",
  "--config",
  "features.apps=false",
] as const;
// Current Codex gives hooks precedence over the historical codex_hooks alias.
const CODEX_NO_HOOK_ARGS = [
  "--config",
  "features.codex_hooks=false",
  "--config",
  "features.hooks=false",
] as const;
const CodexMcpServers = Schema.fromJsonString(
  Schema.Array(Schema.Struct({ name: Schema.String, enabled: Schema.Boolean })),
);
const decodeCodexMcpServers = Schema.decodeEffect(CodexMcpServers);

// mcp_servers={} merges instead of replacing; disable named entries and quote dotted names.
const codexMcpServersOff = (names: ReadonlyArray<string>): string | null =>
  names.length === 0
    ? null
    : `mcp_servers={${names.map((name) => `${JSON.stringify(name)}={enabled=false}`).join(",")}}`;
// Codex splits -c keys at the first "=" and on every dot, so only those names take a dotted flag.
const codexMcpServerOffFlags = (names: ReadonlyArray<string>) =>
  names.flatMap((name) =>
    name.includes(".") || name.includes("=")
      ? []
      : ["--config", `mcp_servers.${name}.enabled=false`],
  );
const encodeJsonString = Schema.encodeEffect(Schema.fromJsonString(Schema.Unknown));
type CodexTextGenerationSnapshot = Pick<ServerProvider, "models" | "version" | "installedVersion">;
// Codex's own snake_case feature names; Codex special-cases an ephemeral "thread_title".
const CODEX_THREAD_SOURCE = {
  generateThreadTitle: "thread_title",
  generateCommitMessage: "commit_message",
  generatePrContent: "pr_content",
  generateBranchName: "branch_name",
  generateReviewGuide: "review_guide",
  generateTranscriptionPostProcessing: "transcription_post_processing",
  judge: "judge",
} as const satisfies Record<TextGenerationOperations.Operation, string>;
// Without it `codex exec` tags these threads "user", like a user's own chat. Codex 0.150 added it.
const codexThreadSourceArgs = (
  snapshot: CodexTextGenerationSnapshot,
  operation: TextGenerationOperations.Operation,
) => {
  const version =
    snapshot.installedVersion !== undefined ? snapshot.installedVersion : snapshot.version;
  return version != null &&
    parseSemver(version) !== null &&
    compareSemverVersions(version, "0.150.0") >= 0
    ? ["--thread-source", CODEX_THREAD_SOURCE[operation]]
    : [];
};
export const makeCodexTextGeneration = Effect.fn("makeCodexTextGeneration")(function* (
  codexConfig: CodexRuntimeSettings,
  environment?: NodeJS.ProcessEnv,
  getSnapshot: Effect.Effect<CodexTextGenerationSnapshot> = Effect.succeed({
    models: [],
    version: null,
  }),
  prepareLaunch?: Effect.Effect<void, TextGenerationError>,
) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const commandSpawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const serverConfig = yield* Effect.service(ServerConfig.ServerConfig);
  const resolvedEnvironment = environment ?? process.env;

  const readStreamAsString = <E>(
    operation: string,
    stream: Stream.Stream<Uint8Array, E>,
  ): Effect.Effect<string, TextGenerationError> =>
    stream.pipe(
      Stream.decodeText(),
      Stream.runFold(
        () => "",
        (acc, chunk) => acc + chunk,
      ),
      Effect.mapError((cause) =>
        normalizeCliError("codex", operation, cause, "Failed to collect process output"),
      ),
    );

  const removeTempFileDir = (filePath: string): Effect.Effect<void, never> =>
    fileSystem.remove(path.dirname(filePath), { recursive: true }).pipe(Effect.ignore);

  // Background fibers may inherit closed scopes that immediately reap temp files; write unscoped.
  const writeTempFile = (
    operation: string,
    prefix: string,
    content: string,
  ): Effect.Effect<string, TextGenerationError> =>
    fileSystem
      .makeTempFile({
        prefix: `noli-${prefix}-${process.pid}-`,
      })
      .pipe(
        // Codex cannot open a path that runs through a symlinked temp directory (Arch's /tmp),
        // so hand it the resolved path.
        Effect.flatMap((filePath) =>
          fileSystem.realPath(filePath).pipe(Effect.orElseSucceed(() => filePath)),
        ),
        Effect.tap((filePath) =>
          fileSystem
            .writeFileString(filePath, content)
            .pipe(Effect.onError(() => removeTempFileDir(filePath))),
        ),
        Effect.mapError(
          (cause) =>
            new TextGenerationError({
              operation,
              detail: `Failed to write temp file`,
              cause,
            }),
        ),
      );

  const encodeJsonForOperation = (
    operation: TextGenerationOperations.Operation,
    value: unknown,
  ): Effect.Effect<string, TextGenerationError> =>
    encodeJsonString(value).pipe(
      Effect.mapError(
        (cause) =>
          new TextGenerationError({
            operation,
            detail: "Failed to encode structured output schema.",
            cause,
          }),
      ),
    );

  const materializeImageAttachments = Effect.fn("materializeImageAttachments")(function* (
    attachments: TextGenerationOperations.Request<Schema.Top>["attachments"],
  ) {
    if (!attachments || attachments.length === 0) {
      return [];
    }

    const imagePaths: string[] = [];
    for (const attachment of attachments) {
      if (attachment.type !== "image") {
        continue;
      }

      const resolvedPath = resolveAttachmentPath({
        attachmentsDir: serverConfig.attachmentsDir,
        attachment,
      });
      if (!resolvedPath || !path.isAbsolute(resolvedPath)) {
        continue;
      }
      const fileInfo = yield* fileSystem.stat(resolvedPath).pipe(Effect.orElseSucceed(() => null));
      if (!fileInfo || fileInfo.type !== "File") {
        continue;
      }
      imagePaths.push(resolvedPath);
    }
    return imagePaths;
  });

  // No override turns every MCP server off, so a run whose servers cannot be listed would leave
  // them able to act on the prompt; it fails instead.
  const listEnabledMcpServers = Effect.fn("listEnabledMcpServers")(function* (input: {
    readonly operation: TextGenerationOperations.Operation;
    readonly binary: string;
    readonly cwd: string;
    readonly env: NodeJS.ProcessEnv;
    readonly launchArgs: ReadonlyArray<string>;
  }) {
    const failed = (reason: string, cause?: unknown) =>
      Effect.logWarning("codex mcp list failed; text generation stops", { reason }).pipe(
        Effect.andThen(
          Effect.fail(
            new TextGenerationError({
              operation: input.operation,
              detail: "Codex could not list its MCP servers to turn them off for this request.",
              ...(cause === undefined ? {} : { cause }),
            }),
          ),
        ),
      );
    const listed = yield* Effect.gen(function* () {
      const spawnCommand = yield* resolveSpawnCommand(
        input.binary,
        [...input.launchArgs, ...CODEX_NO_PLUGIN_ARGS, "mcp", "list", "--json"],
        { env: input.env },
      );
      const child = yield* commandSpawner.spawn(
        ChildProcess.make(spawnCommand.command, spawnCommand.args, {
          env: input.env,
          cwd: input.cwd,
          shell: spawnCommand.shell,
          forceKillAfter: "1 second",
        }),
      );
      const [stdout, , exitCode] = yield* Effect.all(
        [
          child.stdout.pipe(Stream.decodeText(), Stream.mkString),
          child.stderr.pipe(Stream.runDrain),
          child.exitCode,
        ],
        { concurrency: "unbounded" },
      );
      return { stdout, exitCode };
    }).pipe(
      Effect.scoped,
      Effect.timeoutOption(CODEX_MCP_LIST_TIMEOUT_MS),
      Effect.catch((cause) => failed("spawn", cause)),
    );
    if (Option.isNone(listed)) return yield* failed("timeout");
    if (listed.value.exitCode !== 0) return yield* failed("exit");
    const servers = yield* decodeCodexMcpServers(listed.value.stdout).pipe(
      Effect.catch((cause) => failed("decode", cause)),
    );
    return servers.filter((server) => server.enabled).map((server) => server.name);
  });

  /** What a run launches with: the runtime, model, effort and the MCP servers to turn off. */
  const resolveCodexLaunch = Effect.fn("resolveCodexLaunch")(function* (
    operation: TextGenerationOperations.Operation,
    modelSelection: ModelSelection,
    cwd: string,
  ) {
    if (prepareLaunch !== undefined) yield* prepareLaunch;
    const effectiveConfig = codexConfig;
    const effectiveEnvironment = resolvedEnvironment;
    const snapshot = yield* getSnapshot;
    const models = snapshot.models;
    const requestedModel = modelSelection.model;
    const listed = models.filter((candidate) => !candidate.isCustom);
    // An unlisted slug is one this account can't run, e.g. gpt-6-luna on a ChatGPT login.
    const requestedFamily = codexModelFamily(requestedModel);
    const matchedModel =
      models.find((candidate) => candidate.slug === requestedModel)?.slug ??
      // Managed snapshots omit configured custom models; send those as requested.
      readCustomModelEntries(codexConfig.customModels).find(
        (entry) => entry.slug === requestedModel,
      )?.slug ??
      listed.find((candidate) => codexModelFamily(candidate.slug) === requestedFamily)?.slug;
    const model =
      matchedModel ??
      listed.find((candidate) => candidate.isDefault)?.slug ??
      listed.find((candidate) => !candidate.isLegacy)?.slug ??
      listed[0]?.slug ??
      requestedModel;
    // The selection's options were chosen for the requested model and may not fit a fallback.
    const fellBack = matchedModel === undefined && model !== requestedModel;
    const launchArgs = resolveCodexLaunchArgs(effectiveConfig.launchArgs, effectiveEnvironment);
    const reasoningEffort =
      (fellBack
        ? undefined
        : getModelSelectionStringOptionValue(modelSelection, "reasoningEffort")) ??
      DEFAULT_TEXT_GENERATION_REASONING_EFFORT;
    const serviceTier = fellBack ? undefined : getCodexServiceTierOptionValue(modelSelection);
    // The managed release through `current`: a managed runtime's config names no binary.
    const binary = codexConfig.binaryPath;
    const env = {
      ...codexAppServerEnvironment(effectiveEnvironment),
      ...(effectiveConfig.homePath
        ? {
            CODEX_HOME: expandHomePath(effectiveConfig.homePath, yield* HostProcess.HomeDirectory),
          }
        : {}),
    };
    const enabledMcpServers = yield* listEnabledMcpServers({
      operation,
      binary,
      cwd,
      env,
      launchArgs: codexMcpListLaunchArgs(launchArgs),
    });
    const execLaunchArgs = codexExecLaunchArgs(launchArgs);
    // A user's daybreak=true fails models without Daybreak. Strict config rejects the key
    // before Codex 0.161. Probe the executable because discovery may predate a CLI replacement.
    // Unknown versions leave the key unset.
    const strictConfig = execLaunchArgs.includes("--strict-config");
    const strictConfigVersion = strictConfig
      ? yield* probeCodexCliVersion({ binaryPath: binary, cwd, environment: env })
      : null;
    const disableDaybreak =
      !strictConfig ||
      (strictConfigVersion != null &&
        parseSemver(strictConfigVersion) !== null &&
        compareSemverVersions(strictConfigVersion, "0.161.0") >= 0);
    return {
      snapshot,
      model,
      reasoningEffort,
      serviceTier,
      binary,
      env,
      effectiveConfig,
      effectiveEnvironment,
      enabledMcpServers,
      launchArgs,
      execLaunchArgs,
      disableDaybreak,
    };
  });

  const runCodexJson = Effect.fn("runCodexJson")(function* <S extends Schema.Top>({
    operation,
    cwd,
    prompt,
    outputSchema: outputSchemaJson,
    modelSelection,
    attachments,
    investigate,
  }: TextGenerationOperations.Request<S>): Effect.fn.Return<
    S["Type"],
    TextGenerationError,
    S["DecodingServices"]
  > {
    const imagePaths = yield* materializeImageAttachments(attachments);
    const schemaJson = yield* encodeJsonForOperation(
      operation,
      toJsonSchemaObject(outputSchemaJson),
    );
    const schemaPath = yield* writeTempFile(operation, "codex-schema", schemaJson);
    const outputPath = yield* writeTempFile(operation, "codex-output", "").pipe(
      Effect.onError(() => removeTempFileDir(schemaPath)),
    );

    const runCodexCommand = Effect.fn("runCodexJson.runCodexCommand")(function* () {
      const {
        snapshot,
        model,
        reasoningEffort,
        serviceTier,
        binary,
        env,
        effectiveEnvironment,
        enabledMcpServers,
        execLaunchArgs,
        disableDaybreak,
      } = yield* resolveCodexLaunch(operation, modelSelection, cwd);
      const mcpServersOff = codexMcpServersOff(enabledMcpServers);
      // A launch-arg mcp_servers={...} table replaces ours and can re-enable dotted names.
      const launchArgsSetMcpTable = execLaunchArgs.some((arg) => /\bmcp_servers\s*=/.test(arg));
      const spawnCommand = yield* resolveSpawnCommand(
        binary,
        [
          "exec",
          // Before launch args: a later table would replace servers their -c flags define.
          ...(mcpServersOff ? ["--config", mcpServersOff] : []),
          ...execLaunchArgs,
          // A user's MCP server could act on the text-generation prompt.
          ...CODEX_NO_PLUGIN_ARGS,
          ...(mcpServersOff && launchArgsSetMcpTable ? ["--config", mcpServersOff] : []),
          // After launch args, so a launch arg's enabled=true cannot turn a server back on.
          ...codexMcpServerOffFlags(enabledMcpServers),
          "--ephemeral",
          ...codexThreadSourceArgs(snapshot, operation),
          "--skip-git-repo-check",
          "-s",
          "read-only",
          "--model",
          model,
          "--config",
          `model_reasoning_effort="${reasoningEffort}"`,
          ...CODEX_NO_HOOK_ARGS,
          ...(disableDaybreak ? ["--config", "daybreak=false"] : []),
          ...(serviceTier ? ["--config", `service_tier="${serviceTier}"`] : []),
          "--output-schema",
          schemaPath,
          "--output-last-message",
          outputPath,
          ...imagePaths.flatMap((imagePath) => ["--image", imagePath]),
          "-",
        ],
        { env: effectiveEnvironment },
      );
      const command = ChildProcess.make(spawnCommand.command, spawnCommand.args, {
        env,
        cwd,
        shell: spawnCommand.shell,
        stdin: {
          stream: Stream.encodeText(Stream.make(prompt)),
        },
        forceKillAfter: "1 second",
      });

      const child = yield* commandSpawner
        .spawn(command)
        .pipe(
          Effect.mapError((cause) =>
            normalizeCliError("codex", operation, cause, "Failed to spawn Codex CLI process"),
          ),
        );

      const [stdout, stderr, exitCode] = yield* Effect.all(
        [
          readStreamAsString(operation, child.stdout),
          readStreamAsString(operation, child.stderr),
          child.exitCode.pipe(
            Effect.mapError((cause) =>
              normalizeCliError("codex", operation, cause, "Failed to read Codex CLI exit code"),
            ),
          ),
        ],
        { concurrency: "unbounded" },
      );

      if (exitCode !== 0) {
        const stderrDetail = stderr.trim();
        const stdoutDetail = stdout.trim();
        const detail = stderrDetail.length > 0 ? stderrDetail : stdoutDetail;
        return yield* new TextGenerationError({
          operation,
          detail:
            detail.length > 0
              ? `Codex CLI command failed: ${detail}`
              : `Codex CLI command failed with code ${exitCode}.`,
        });
      }
    });

    const cleanup = Effect.all([removeTempFileDir(schemaPath), removeTempFileDir(outputPath)], {
      concurrency: "unbounded",
    }).pipe(Effect.asVoid);

    return yield* Effect.gen(function* () {
      yield* runCodexCommand().pipe(
        Effect.scoped,
        Effect.timeoutOption(investigate?.timeoutMs ?? CODEX_TIMEOUT_MS),
        Effect.flatMap(
          Option.match({
            onNone: () =>
              Effect.fail(
                new TextGenerationError({ operation, detail: "Codex CLI request timed out." }),
              ),
            onSome: () => Effect.void,
          }),
        ),
      );

      const decodeOutput = Schema.decodeEffect(Schema.fromJsonString(outputSchemaJson));

      return yield* fileSystem.readFileString(outputPath).pipe(
        Effect.mapError(
          (cause) =>
            new TextGenerationError({
              operation,
              detail: "Failed to read Codex output file.",
              cause,
            }),
        ),
        Effect.flatMap(decodeOutput),
        Effect.catchTags({
          SchemaError: (cause) =>
            Effect.fail(
              new TextGenerationError({
                operation,
                detail: "Codex returned invalid structured output.",
                cause,
              }),
            ),
        }),
      );
    }).pipe(Effect.ensuring(cleanup));
  });

  // S14's warm recipe: one app-server thread, one turn per call, in the pool's private folder.
  const openJudgeSession = Effect.fn("CodexTextGeneration.openJudgeSession")(
    function* (
      modelSelection: ModelSelection,
      directory: Effect.Effect<string, TextGenerationError>,
    ) {
      const judgeDirectory = yield* directory;
      const failed = (detail: string, cause?: unknown) =>
        new TextGenerationError({
          operation: "judge",
          detail,
          ...(cause === undefined ? {} : { cause }),
        });
      const launch = yield* resolveCodexLaunch("judge", modelSelection, judgeDirectory);
      const { client } = yield* withCodexAppServerClient({
        binaryPath: launch.binary,
        ...(launch.effectiveConfig.homePath === undefined
          ? {}
          : { homePath: launch.effectiveConfig.homePath }),
        // A user's plugin, app or hook could act on the judge's prompt.
        launchArgs: [launch.launchArgs, ...CODEX_NO_PLUGIN_ARGS, ...CODEX_NO_HOOK_ARGS].join(" "),
        cwd: judgeDirectory,
        environment: launch.effectiveEnvironment,
      }).pipe(
        Effect.mapError((cause) => failed("Codex could not start its judge session.", cause)),
      );
      const { thread } = yield* client
        .request("thread/start", {
          cwd: judgeDirectory,
          approvalPolicy: "never",
          sandbox: "read-only",
          ephemeral: true,
          model: launch.model,
          ...(codexThreadSourceArgs(launch.snapshot, "judge").length > 0
            ? { threadSource: CODEX_THREAD_SOURCE.judge }
            : {}),
          ...(launch.serviceTier ? { serviceTier: launch.serviceTier } : {}),
          config: {
            model_reasoning_effort: launch.reasoningEffort,
            ...(launch.disableDaybreak ? { daybreak: false } : {}),
            // A table merges with the user's servers, so naming each turns it off.
            ...(launch.enabledMcpServers.length === 0
              ? {}
              : {
                  mcp_servers: Object.fromEntries(
                    launch.enabledMcpServers.map((name) => [name, { enabled: false }]),
                  ),
                }),
          },
        })
        .pipe(Effect.mapError((cause) => failed("Codex could not open its judge thread.", cause)));
      let current:
        | {
            text: string;
            tokens: UsageTokenTotals | undefined;
            readonly done: Deferred.Deferred<
              TextGenerationOperations.WarmJudgeReply,
              TextGenerationError
            >;
          }
        | undefined;
      yield* client.handleServerNotification("item/completed", (payload) =>
        Effect.sync(() => {
          if (current === undefined || payload.threadId !== thread.id) return;
          if (payload.item.type === "agentMessage") current.text = payload.item.text;
        }),
      );
      // Codex reports a turn's usage before it completes the turn.
      yield* client.handleServerNotification("thread/tokenUsage/updated", (payload) =>
        Effect.sync(() => {
          if (current === undefined || payload.threadId !== thread.id) return;
          const last = payload.tokenUsage.last;
          current.tokens = {
            uncachedInputTokens: Math.max(0, last.inputTokens - last.cachedInputTokens),
            cachedInputTokens: last.cachedInputTokens,
            cacheCreationTokens: last.cacheWriteInputTokens ?? 0,
            outputTokens: last.outputTokens,
            reasoningTokens: last.reasoningOutputTokens,
          };
        }),
      );
      yield* client.handleServerNotification("turn/completed", (payload) => {
        if (current === undefined || payload.threadId !== thread.id) return Effect.void;
        const { text, tokens, done } = current;
        return (
          payload.turn.status === "completed"
            ? Deferred.succeed(done, { text, tokens })
            : Deferred.fail(
                done,
                failed(payload.turn.error?.message ?? `Codex's judge turn ${payload.turn.status}.`),
              )
        ).pipe(Effect.asVoid);
      });
      const session: TextGenerationOperations.WarmJudgeSession = {
        ask: Effect.fn("CodexTextGeneration.judgeSession.ask")(
          function* (prompt) {
            const done = yield* Deferred.make<
              TextGenerationOperations.WarmJudgeReply,
              TextGenerationError
            >();
            current = { text: "", tokens: undefined, done };
            yield* client
              .request("turn/start", {
                threadId: thread.id,
                input: [{ type: "text", text: prompt }],
                effort: launch.reasoningEffort,
              })
              .pipe(Effect.mapError((cause) => failed("Codex refused the judge turn.", cause)));
            return yield* Deferred.await(done);
          },
          Effect.ensuring(
            Effect.sync(() => {
              current = undefined;
            }),
          ),
        ),
      };
      return session;
    },
    Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, commandSpawner),
  );

  const warmJudge = yield* TextGenerationOperations.makeWarmJudge("Codex", openJudgeSession);
  return {
    ...TextGenerationOperations.fromRunner("CodexTextGeneration", runCodexJson, {
      enforcesOutputSchema: true,
    }),
    judge: warmJudge.judge,
    closeJudgeSessions: warmJudge.close,
  };
});
