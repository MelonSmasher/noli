import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";

import { NOLI_PROJECT_FILE_NAME, type NoliProjectFile } from "@noli/contracts";
import { NoliProjectFileFromJson } from "@noli/shared/noliProjectFile";

const decodeNoliProjectFileJson = Schema.decodeEffect(NoliProjectFileFromJson);

export class NoliProjectFileLoadError extends Schema.TaggedError<NoliProjectFileLoadError>()(
  "NoliProjectFileLoadError",
  {
    operation: Schema.Literals(["read", "decode"]),
    workspaceRoot: Schema.String,
    filePath: Schema.String,
    cause: Schema.Defect(),
  },
) {
  override get message(): string {
    return `Failed to ${this.operation} ${NOLI_PROJECT_FILE_NAME} at ${this.filePath}.`;
  }
}

export class NoliProjectFileLoader extends Context.Service<
  NoliProjectFileLoader,
  {
    /** Never fails; missing/unreadable/invalid files return none, with warnings for invalid files. */
    readonly load: (workspaceRoot: string) => Effect.Effect<Option.Option<NoliProjectFile>>;
  }
>()("noli/project/NoliProjectFileLoader") {}

const logNoliProjectFileLoadError = (error: NoliProjectFileLoadError) =>
  Effect.logWarning(error).pipe(
    Effect.annotateLogs({
      operation: error.operation,
      workspaceRoot: error.workspaceRoot,
      filePath: error.filePath,
      errorTag: error._tag,
    }),
  );

/** @public */
export const make = Effect.gen(function* () {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;

  const load: NoliProjectFileLoader["Service"]["load"] = Effect.fn("NoliProjectFileLoader.load")(
    function* (workspaceRoot) {
      const filePath = path.join(workspaceRoot, NOLI_PROJECT_FILE_NAME);
      const raw = yield* fileSystem.readFileString(filePath).pipe(
        Effect.asSome,
        Effect.catchTags({
          PlatformError: (error) =>
            error.reason._tag === "NotFound"
              ? Effect.succeed(Option.none<string>())
              : logNoliProjectFileLoadError(
                  new NoliProjectFileLoadError({
                    operation: "read",
                    workspaceRoot,
                    filePath,
                    cause: error,
                  }),
                ).pipe(Effect.as(Option.none<string>())),
        }),
      );
      if (Option.isNone(raw)) {
        return Option.none<NoliProjectFile>();
      }
      return yield* decodeNoliProjectFileJson(raw.value).pipe(
        Effect.asSome,
        Effect.catchTags({
          SchemaError: (error) =>
            logNoliProjectFileLoadError(
              new NoliProjectFileLoadError({
                operation: "decode",
                workspaceRoot,
                filePath,
                cause: error,
              }),
            ).pipe(Effect.as(Option.none<NoliProjectFile>())),
        }),
      );
    },
  );

  return NoliProjectFileLoader.of({ load });
});

export const layer = Layer.effect(NoliProjectFileLoader, make);
