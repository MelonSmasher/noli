/**
 * Bundled skills in each managed home: `$CLAUDE_CONFIG_DIR/skills`, the shared Codex `skills`, and
 * `<gemini-dir>/config/skills`. Claude and Codex hide a disabled skill per session; Antigravity
 * cannot, so its profiles leave out the skills the settings disable.
 */
import { isSkillDisabled } from "@noli/shared/agentTools";
import { writeFileStringAtomically } from "@noli/shared/atomicWrite";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Stream from "effect/Stream";

import * as ServerConfig from "../config.ts";
import * as Settings from "../serverSettings.ts";
import { BUNDLED_SKILLS } from "./bundledSkillTexts.ts";
import {
  antigravityManagedProfiles,
  claudeManagedHome,
  codexManagedSharedHome,
} from "./managedHomes.ts";

/** Antigravity's global skills directory under one profile's `--gemini-dir`. */
export const antigravitySkillsPath = (path: Path.Path, profileDirectory: string) =>
  path.join(profileDirectory, "config", "skills");

/** Writes each bundled skill whose contents differ, and removes the ones `disabledSkills` names. */
export const writeBundledSkills = Effect.fn("BundledSkills.write")(function* (
  skillsDirectory: string,
  disabledSkills: ReadonlyArray<string>,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  for (const skill of BUNDLED_SKILLS) {
    const directory = path.join(skillsDirectory, skill.name);
    if (isSkillDisabled(disabledSkills, skill.name)) {
      yield* fs.remove(directory, { recursive: true, force: true });
      continue;
    }
    const filePath = path.join(directory, "SKILL.md");
    const current = yield* fs
      .readFileString(filePath)
      .pipe(Effect.orElseSucceed((): string | undefined => undefined));
    if (current !== skill.contents) {
      yield* writeFileStringAtomically({ filePath, contents: skill.contents });
    }
  }
});

/** Renders the skills into every managed home that exists or is shared. */
export const renderBundledSkills = Effect.fn("BundledSkills.render")(function* (
  stateDir: string,
  disabledSkills: ReadonlyArray<string>,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  yield* writeBundledSkills(path.join(claudeManagedHome(path, stateDir), "skills"), []);
  yield* writeBundledSkills(path.join(codexManagedSharedHome(path, stateDir), "skills"), []);
  const profilesDirectory = antigravityManagedProfiles(path, stateDir);
  const profiles = yield* fs
    .readDirectory(profilesDirectory)
    .pipe(Effect.orElseSucceed((): ReadonlyArray<string> => []));
  for (const profile of profiles) {
    const profileDirectory = path.join(profilesDirectory, profile);
    const info = yield* fs.stat(profileDirectory).pipe(Effect.option);
    if (info._tag === "Some" && info.value.type === "Directory") {
      yield* writeBundledSkills(antigravitySkillsPath(path, profileDirectory), disabledSkills);
    }
  }
});

/** Renders at startup and again whenever the disabled skills change; a failed write is logged. */
export const layer = Layer.effectDiscard(
  Effect.gen(function* () {
    const settings = yield* Settings.ServerSettingsService;
    const { stateDir } = yield* ServerConfig.ServerConfig;
    const changes = yield* settings.subscribeChanges;
    const render = (disabledSkills: ReadonlyArray<string>) =>
      renderBundledSkills(stateDir, disabledSkills).pipe(
        Effect.catchCause((cause) =>
          Effect.logWarning("Could not write the bundled skills into the managed homes", cause),
        ),
      );
    const initial = yield* settings.getSettings.pipe(
      Effect.map((current) => current.disabledSkills),
      Effect.orElseSucceed((): ReadonlyArray<string> => []),
    );
    yield* Stream.concat(
      Stream.make(initial),
      changes.pipe(Stream.map((current) => current.disabledSkills)),
    ).pipe(
      Stream.changesWith(
        (left, right) => left.length === right.length && left.every((name, i) => name === right[i]),
      ),
      Stream.runForEach(render),
      Effect.forkScoped,
    );
  }),
);
