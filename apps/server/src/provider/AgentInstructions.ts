/**
 * `agentInstructions` rendered natively into each home Noli owns: `$CLAUDE_CONFIG_DIR/CLAUDE.md`,
 * the shared Codex home's `AGENTS.md` (every shadow home links it), and Antigravity's global rules
 * at `<gemini-dir>/config/GEMINI.md`. A project's own instruction files load as each client loads them.
 */
import { writeFileStringAtomically } from "@noli/shared/atomicWrite";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Stream from "effect/Stream";

import * as ServerConfig from "../config.ts";
import * as Settings from "../serverSettings.ts";
import {
  antigravityManagedProfiles,
  claudeManagedHome,
  codexManagedSharedHome,
} from "./managedHomes.ts";

/** Antigravity's global rules file under one profile's `--gemini-dir`. */
export const antigravityInstructionsPath = (path: Path.Path, profileDirectory: string) =>
  path.join(profileDirectory, "config", "GEMINI.md");

/** Writes the file when its contents differ, and removes it when the instructions are empty. */
export const writeAgentInstructionsFile = Effect.fn("AgentInstructions.writeFile")(function* (
  filePath: string,
  instructions: string,
) {
  const fs = yield* FileSystem.FileSystem;
  if (instructions === "") {
    yield* fs.remove(filePath, { force: true });
    return;
  }
  const contents = `${instructions}\n`;
  const current = yield* fs
    .readFileString(filePath)
    .pipe(Effect.orElseSucceed((): string | undefined => undefined));
  if (current === contents) return;
  yield* writeFileStringAtomically({ filePath, contents });
});

/** Renders the instructions into every managed home that exists or is shared. */
export const renderAgentInstructions = Effect.fn("AgentInstructions.render")(function* (
  stateDir: string,
  instructions: string,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const profilesDirectory = antigravityManagedProfiles(path, stateDir);
  const profiles = yield* fs
    .readDirectory(profilesDirectory)
    .pipe(Effect.orElseSucceed((): ReadonlyArray<string> => []));
  const files = [
    path.join(claudeManagedHome(path, stateDir), "CLAUDE.md"),
    path.join(codexManagedSharedHome(path, stateDir), "AGENTS.md"),
  ];
  for (const profile of profiles) {
    const profileDirectory = path.join(profilesDirectory, profile);
    const info = yield* fs.stat(profileDirectory).pipe(Effect.option);
    if (info._tag === "Some" && info.value.type === "Directory") {
      files.push(antigravityInstructionsPath(path, profileDirectory));
    }
  }
  yield* Effect.forEach(files, (file) => writeAgentInstructionsFile(file, instructions), {
    discard: true,
  });
});

/** Renders at startup and again whenever the setting changes; a failed write is logged. */
export const layer = Layer.effectDiscard(
  Effect.gen(function* () {
    const settings = yield* Settings.ServerSettingsService;
    const { stateDir } = yield* ServerConfig.ServerConfig;
    const changes = yield* settings.subscribeChanges;
    const render = (instructions: string) =>
      renderAgentInstructions(stateDir, instructions).pipe(
        Effect.catchCause((cause) =>
          Effect.logWarning("Could not write the agent instructions into the managed homes", cause),
        ),
      );
    const initial = yield* settings.getSettings.pipe(
      Effect.map((current) => current.agentInstructions),
      Effect.orElseSucceed(() => undefined),
    );
    yield* Stream.concat(
      initial === undefined ? Stream.empty : Stream.make(initial),
      changes.pipe(Stream.map((current) => current.agentInstructions)),
    ).pipe(Stream.changes, Stream.runForEach(render), Effect.forkScoped);
  }),
);
