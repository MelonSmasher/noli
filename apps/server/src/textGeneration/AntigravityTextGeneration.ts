import { type ModelSelection, ProviderSetupError, TextGenerationError } from "@noli/contracts";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import { type AcpError, AcpRequestError } from "effect-acp/errors";

import {
  antigravityThinkingConfig,
  applyAntigravityAcpModelSelection,
} from "../provider/acp/AntigravityAcpSupport.ts";
import { removeAntigravitySessionFiles } from "../provider/acp/AntigravitySessionFiles.ts";
import {
  ANTIGRAVITY_SIGN_IN_REQUIRED_MESSAGE,
  isAntigravitySignInRequiredError,
} from "../provider/antigravityAuthSupport.ts";
import type * as AcpSessionRuntime from "@noli/provider-acp/server/AcpSessionRuntime";
import { collectSessionConfigOptionValues } from "@noli/provider-acp/server/runtimeModel";
import * as TextGenerationOperations from "@noli/provider-core/server/textGenerationOperations";

const ANTIGRAVITY_TIMEOUT_MS = 180_000;
const MAX_OUTPUT_CHARS = 128_000;
const isTextGenerationError = Schema.is(TextGenerationError);
const isProviderSetupError = Schema.is(ProviderSetupError);
const isNativeSessionId = Schema.is(Schema.String.check(Schema.isUUID(4)));
const Configuration = Schema.Record(Schema.String, Schema.Unknown);
const decodeConfiguration = Schema.decodeEffect(Schema.fromJsonString(Configuration));
const decodeConfigurationObject = Schema.decodeUnknownEffect(Configuration);

type AntigravityTextRuntime = Pick<
  AcpSessionRuntime.AcpSessionRuntime["Service"],
  | "start"
  | "setMode"
  | "getConfigOptions"
  | "getEvents"
  | "setModel"
  | "setConfigOption"
  | "prompt"
  | "cancel"
  | "handleSessionUpdate"
  | "handleRequestPermission"
  | "handleElicitation"
  | "handleReadTextFile"
  | "handleWriteTextFile"
  | "handleCreateTerminal"
  | "handleTerminalOutput"
  | "handleTerminalWaitForExit"
  | "handleTerminalKill"
  | "handleTerminalRelease"
  | "handleUnknownExtRequest"
>;

export interface AntigravityTextGenerationOptions {
  readonly profileDirectory: string;
  readonly defaultModel?: Effect.Effect<string | undefined>;
  readonly makeRuntime: (
    cwd: string,
  ) => Effect.Effect<AntigravityTextRuntime, AcpError | ProviderSetupError, Scope.Scope>;
  readonly withProcess: <A, E, R>(
    stop: Effect.Effect<void>,
    task: Effect.Effect<A, E, R>,
  ) => Effect.Effect<A, E | ProviderSetupError, R | Scope.Scope>;
}

/** Global hooks and MCP servers can run before a helper can deny a tool request. */
export const isAntigravityTextGenerationAvailable = Effect.fn(
  "isAntigravityTextGenerationAvailable",
)(function* (profileDirectory: string) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  for (const name of ["hooks.json", "mcp_config.json"]) {
    const configurationPath = path.join(profileDirectory, "config", name);
    if (!(yield* fs.exists(configurationPath))) {
      continue;
    }
    const info = yield* fs.stat(configurationPath);
    if (info.type !== "File" || info.size > 64_000n) {
      return false;
    }
    // CLI 1.5.8 writes a 0-byte mcp_config.json before any server exists.
    const empty = yield* fs.readFileString(configurationPath).pipe(
      Effect.flatMap((text) =>
        text.trim().length === 0
          ? Effect.succeed(true)
          : decodeConfiguration(text).pipe(
              Effect.flatMap((configuration) =>
                decodeConfigurationObject(
                  configuration[name === "hooks.json" ? "hooks" : "mcpServers"] ?? configuration,
                ),
              ),
              Effect.map((configuration) => Object.keys(configuration).length === 0),
            ),
      ),
      Effect.orElseSucceed(() => false),
    );
    if (!empty) return false;
  }
  return true;
});

export const makeAntigravityTextGeneration = Effect.fn("makeAntigravityTextGeneration")(function* (
  options: AntigravityTextGenerationOptions,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const hasOnlyRuntimeDirectories = Effect.fn(
    "AntigravityTextGeneration.hasOnlyRuntimeDirectories",
  )(function* (cwd: string) {
    const root = yield* fs.realPath(cwd);
    // ACP creates these empty skill directories before the first prompt.
    const allowed = new Set([
      path.join(root, ".agents"),
      path.join(root, ".agents", "skills"),
      path.join(root, ".gemini"),
      path.join(root, ".gemini", "skills"),
    ]);
    const directories = [root];
    for (const directory of directories) {
      for (const name of yield* fs.readDirectory(directory)) {
        const entry = path.join(directory, name);
        if (
          !allowed.has(entry) ||
          (yield* fs.realPath(entry)) !== entry ||
          (yield* fs.stat(entry)).type !== "Directory"
        ) {
          return false;
        }
        directories.push(entry);
      }
    }
    return true;
  });

  const available = isAntigravityTextGenerationAvailable(options.profileDirectory).pipe(
    Effect.provideService(FileSystem.FileSystem, fs),
    Effect.provideService(Path.Path, path),
  );

  const unavailable = (operation: TextGenerationOperations.Operation) =>
    new TextGenerationError({
      operation,
      detail:
        "Antigravity text generation is unavailable for profiles with global hooks or MCP configuration. Select another system model.",
    });

  const asTextGenerationError =
    (operation: TextGenerationOperations.Operation) =>
    (cause: unknown): TextGenerationError =>
      isTextGenerationError(cause)
        ? cause
        : new TextGenerationError({
            operation,
            detail: isProviderSetupError(cause)
              ? cause.detail
              : isAntigravitySignInRequiredError(cause)
                ? ANTIGRAVITY_SIGN_IN_REQUIRED_MESSAGE
                : "Antigravity text generation failed.",
            cause,
          });

  const removeSessionFiles = (sessionId: string | undefined, cwd: string) =>
    removeAntigravitySessionFiles({
      profileDirectory: options.profileDirectory,
      sessionId,
      cwd,
    }).pipe(
      Effect.provideService(FileSystem.FileSystem, fs),
      Effect.provideService(Path.Path, path),
    );

  /** Acknowledges event barriers, refuses tools and user input, and hands reply text on. */
  const guardRuntime = Effect.fn("AntigravityTextGeneration.guardRuntime")(function* (
    runtime: AntigravityTextRuntime,
    reject: (detail: string) => Effect.Effect<void>,
    onText: (sessionId: string, text: string) => Effect.Effect<void>,
  ) {
    yield* runtime.getEvents().pipe(
      Stream.runForEach((event) =>
        event._tag === "EventStreamBarrier"
          ? Deferred.succeed(event.acknowledge, undefined).pipe(Effect.asVoid)
          : Effect.void,
      ),
      Effect.forkScoped,
    );
    const rejectToolRequest = () =>
      reject("Antigravity text generation requested a tool or user input.").pipe(
        Effect.andThen(
          Effect.fail(
            new AcpRequestError({
              code: -32601,
              errorMessage: "Tools and user input are disabled for text generation.",
            }),
          ),
        ),
      );
    yield* runtime.handleRequestPermission(() =>
      reject("Antigravity text generation requested a tool permission or user input.").pipe(
        Effect.as({ outcome: { outcome: "cancelled" as const } }),
      ),
    );
    yield* runtime.handleElicitation(() =>
      reject("Antigravity text generation requested user input.").pipe(
        Effect.as({ action: "decline" as const }),
      ),
    );
    yield* runtime.handleReadTextFile(rejectToolRequest);
    yield* runtime.handleWriteTextFile(rejectToolRequest);
    yield* runtime.handleCreateTerminal(rejectToolRequest);
    yield* runtime.handleTerminalOutput(rejectToolRequest);
    yield* runtime.handleTerminalWaitForExit(rejectToolRequest);
    yield* runtime.handleTerminalKill(rejectToolRequest);
    yield* runtime.handleTerminalRelease(rejectToolRequest);
    yield* runtime.handleUnknownExtRequest(rejectToolRequest);
    yield* runtime.handleSessionUpdate((notification) => {
      const update = notification.update;
      if (update.sessionUpdate === "tool_call" || update.sessionUpdate === "tool_call_update") {
        return reject("Antigravity attempted tool work during text generation.");
      }
      return update.sessionUpdate !== "agent_message_chunk" || update.content.type !== "text"
        ? Effect.void
        : onText(notification.sessionId, update.content.text);
    });
  });

  /** Sets the started session's mode, model and saved thinking level. */
  const configureSession = Effect.fn("AntigravityTextGeneration.configureSession")(function* (
    runtime: AntigravityTextRuntime,
    operation: TextGenerationOperations.Operation,
    modelSelection: ModelSelection,
    sessionId: string,
  ) {
    if (!isNativeSessionId(sessionId)) {
      return yield* new TextGenerationError({
        operation,
        detail: "Antigravity returned an invalid text helper session ID.",
      });
    }
    yield* runtime.setMode("default");
    yield* applyAntigravityAcpModelSelection({
      runtime,
      model: modelSelection.model,
      defaultModel: yield* options.defaultModel ?? Effect.undefined,
      mapError: (cause) =>
        new TextGenerationError({
          operation,
          detail: "Could not select the Antigravity model for text generation.",
          cause,
        }),
    });
    const savedOptions = modelSelection.options;
    if (savedOptions?.length) {
      const thinking = antigravityThinkingConfig(yield* runtime.getConfigOptions);
      const selected = savedOptions.find((option) => option.id === thinking?.id)?.value;
      if (
        thinking !== undefined &&
        typeof selected === "string" &&
        selected !== thinking.currentValue &&
        collectSessionConfigOptionValues(thinking).includes(selected)
      ) {
        yield* runtime.setConfigOption(thinking.id, selected).pipe(
          Effect.catchTags({
            AcpRequestError: (error) =>
              error.code === -32602
                ? Effect.logDebug("Antigravity rejected the saved thinking level", {
                    optionId: thinking.id,
                    value: selected,
                  })
                : Effect.fail(error),
          }),
        );
      }
    }
  });

  const textPrompt = (prompt: string) => [
    {
      type: "text" as const,
      text: [
        "Use only the input below. Do not use tools, read or write files, run commands, or ask questions.",
        "Return only the requested JSON object.",
        "",
        prompt,
      ].join("\n"),
    },
  ];

  const runAntigravityJson = Effect.fn("AntigravityTextGeneration.runJson")(
    function* <S extends Schema.Top>(input: TextGenerationOperations.Request<S>) {
      const { operation } = input;
      const scope = yield* Scope.make();
      yield* Effect.addFinalizer((exit) => Scope.close(scope, exit));
      const helper = Effect.gen(function* () {
        if (!(yield* available)) return yield* unavailable(operation);

        const cwd = yield* fs.makeTempDirectoryScoped({ prefix: "noli-antigravity-text-" });
        let sessionId: string | undefined;
        yield* Effect.addFinalizer(() => removeSessionFiles(sessionId, cwd));

        const rawResult = yield* Effect.gen(function* () {
          const runtime = yield* options.makeRuntime(cwd);
          const output = yield* Ref.make("");
          const rejected = yield* Deferred.make<never, TextGenerationError>();
          const reject = (detail: string) =>
            Deferred.fail(rejected, new TextGenerationError({ operation, detail })).pipe(
              Effect.asVoid,
            );
          yield* guardRuntime(runtime, reject, (id, text) =>
            id !== sessionId
              ? Effect.void
              : Ref.modify(output, (current) =>
                  current.length + text.length > MAX_OUTPUT_CHARS
                    ? [true, current]
                    : [false, current + text],
                ).pipe(
                  Effect.flatMap((exceeded) =>
                    exceeded
                      ? reject("Antigravity text generation exceeded the output limit.")
                      : Effect.void,
                  ),
                ),
          );

          return yield* Effect.gen(function* () {
            const started = yield* runtime.start();
            sessionId = started.sessionId;
            yield* configureSession(runtime, operation, input.modelSelection, started.sessionId);
            const result = yield* runtime.prompt({ prompt: textPrompt(input.prompt) });
            if (yield* Deferred.isDone(rejected)) {
              return yield* Deferred.await(rejected);
            }
            if (result.stopReason === "cancelled") {
              return yield* new TextGenerationError({
                operation,
                detail: "Antigravity text generation was cancelled.",
              });
            }
            return (yield* Ref.get(output)).trim();
          }).pipe(
            Effect.onInterrupt(() =>
              runtime.cancel.pipe(Effect.timeoutOption(2_000), Effect.ignore),
            ),
            Effect.raceFirst(Deferred.await(rejected)),
          );
        }).pipe(Effect.scoped);

        if (!(yield* hasOnlyRuntimeDirectories(cwd))) {
          return yield* new TextGenerationError({
            operation,
            detail: "Antigravity wrote files during text generation.",
          });
        }
        if (!rawResult) {
          return yield* new TextGenerationError({
            operation,
            detail: "Antigravity returned empty text generation output.",
          });
        }
        return yield* TextGenerationOperations.decodeJsonReply(input, "Antigravity", rawResult);
      }).pipe(
        Effect.scoped,
        Effect.timeoutOption(ANTIGRAVITY_TIMEOUT_MS),
        Effect.flatMap(
          Option.match({
            onNone: () =>
              Effect.fail(
                new TextGenerationError({
                  operation,
                  detail: "Antigravity text generation timed out.",
                }),
              ),
            onSome: Effect.succeed,
          }),
        ),
      );

      return yield* options
        .withProcess(Scope.close(scope, Exit.void), helper)
        .pipe(Effect.provideService(Scope.Scope, scope));
    },
    (effect, input) =>
      effect.pipe(Effect.mapError(asTextGenerationError(input.operation)), Effect.scoped),
  );

  // S14's warm recipe: one ACP session, one session/prompt per call, in the pool's private folder.
  const openJudgeSession = Effect.fn("AntigravityTextGeneration.openJudgeSession")(
    function* (
      modelSelection: ModelSelection,
      directory: Effect.Effect<string, TextGenerationError>,
    ) {
      const operation = "judge";
      const failed = (detail: string) => new TextGenerationError({ operation, detail });
      if (!(yield* available)) return yield* unavailable(operation);
      const judgeDirectory = yield* directory;
      let sessionId: string | undefined;
      yield* Effect.addFinalizer(() => removeSessionFiles(sessionId, judgeDirectory));
      const processScope = yield* Scope.make();
      yield* Effect.addFinalizer((exit) => Scope.close(processScope, exit));
      let current:
        | { output: string; readonly rejected: Deferred.Deferred<never, TextGenerationError> }
        | undefined;
      const reject = (detail: string) =>
        current === undefined
          ? Effect.void
          : Deferred.fail(current.rejected, failed(detail)).pipe(Effect.asVoid);
      // Signing out stops the session; its next call then fails and the pool opens a new one.
      const runtime = yield* options
        .withProcess(
          Scope.close(processScope, Exit.void),
          Effect.gen(function* () {
            const runtime = yield* options.makeRuntime(judgeDirectory);
            yield* guardRuntime(runtime, reject, (id, text) => {
              if (current === undefined || id !== sessionId) return Effect.void;
              if (current.output.length + text.length > MAX_OUTPUT_CHARS) {
                return reject("Antigravity text generation exceeded the output limit.");
              }
              current.output += text;
              return Effect.void;
            });
            const started = yield* runtime.start();
            sessionId = started.sessionId;
            yield* configureSession(runtime, operation, modelSelection, started.sessionId);
            return runtime;
          }),
        )
        .pipe(
          Effect.provideService(Scope.Scope, processScope),
          Effect.mapError(asTextGenerationError(operation)),
        );
      const session: TextGenerationOperations.WarmJudgeSession = {
        ask: Effect.fn("AntigravityTextGeneration.judgeSession.ask")(function* (prompt) {
          const call = { output: "", rejected: yield* Deferred.make<never, TextGenerationError>() };
          current = call;
          const result = yield* runtime.prompt({ prompt: textPrompt(prompt) }).pipe(
            Effect.mapError(asTextGenerationError(operation)),
            Effect.raceFirst(Deferred.await(call.rejected)),
            Effect.ensuring(
              Effect.sync(() => {
                current = undefined;
              }),
            ),
          );
          if (yield* Deferred.isDone(call.rejected)) return yield* Deferred.await(call.rejected);
          if (result.stopReason === "cancelled") {
            return yield* failed("Antigravity text generation was cancelled.");
          }
          const wroteFiles = !(yield* hasOnlyRuntimeDirectories(judgeDirectory).pipe(
            Effect.mapError(asTextGenerationError(operation)),
          ));
          if (wroteFiles) return yield* failed("Antigravity wrote files during text generation.");
          const text = call.output.trim();
          if (!text) return yield* failed("Antigravity returned empty text generation output.");
          // The ACP runtime surfaces no usage for a prompt, so these calls carry no tokens.
          return { text };
        }),
      };
      return session;
    },
    Effect.mapError(asTextGenerationError("judge")),
  );

  const warmJudge = yield* TextGenerationOperations.makeWarmJudge("Antigravity", openJudgeSession);
  return {
    ...TextGenerationOperations.fromRunner(
      "AntigravityTextGeneration",
      TextGenerationOperations.withoutInvestigation("Antigravity", runAntigravityJson),
    ),
    judge: warmJudge.judge,
    closeJudgeSessions: warmJudge.close,
  };
});
