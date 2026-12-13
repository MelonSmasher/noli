/**
 * Copies bundled and custom skills into the Claude home, the shared Codex home (account shadow
 * homes link it), every OpenCode instance home and every Antigravity profile. Claude, Codex and
 * OpenCode hide a disabled skill per session; Antigravity cannot, so its profiles leave out the
 * skills the settings disable.
 */
import { isSkillDisabled } from "@noli/shared/agentTools";
import { writeFileStringAtomically } from "@noli/shared/atomicWrite";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";

import { BUNDLED_SKILLS } from "../provider/bundledSkillTexts.ts";
import {
  antigravityManagedProfiles,
  claudeManagedHome,
  codexManagedSharedHome,
  opencodeManagedHomes,
} from "../provider/managedHomes.ts";
import { SKILL_DOCUMENT } from "./SkillPrepare.ts";

/** `<stateDir>/skills`: the custom store, the operations journal and staging. */
export const skillsStateDirectory = (path: Path.Path, stateDir: string) =>
  path.join(stateDir, "skills");

/** Each custom skill's one canonical folder; the harness homes hold copies. */
export const customSkillsDirectory = (path: Path.Path, stateDir: string) =>
  path.join(skillsStateDirectory(path, stateDir), "custom");

/** Antigravity's global skills directory under one profile's `--gemini-dir`. */
export const antigravitySkillsPath = (path: Path.Path, profileDirectory: string) =>
  path.join(profileDirectory, "config", "skills");

// The custom skills last copied into the homes, so a removed one is taken out of them again.
const RenderedManifest = Schema.fromJsonString(Schema.Array(Schema.String));
const decodeManifest = Schema.decodeUnknownOption(RenderedManifest);
const encodeManifest = Schema.encodeSync(RenderedManifest);

/** The custom skills in the store: folder names that hold a `SKILL.md`. */
export const readCustomSkillNames = Effect.fn("SkillRender.readCustomSkillNames")(function* (
  stateDir: string,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const store = customSkillsDirectory(path, stateDir);
  const names = yield* fs
    .readDirectory(store)
    .pipe(Effect.orElseSucceed((): ReadonlyArray<string> => []));
  const present: Array<string> = [];
  for (const name of names.toSorted()) {
    if (name.startsWith(".")) continue;
    if (
      yield* fs
        .exists(path.join(store, name, SKILL_DOCUMENT))
        .pipe(Effect.orElseSucceed(() => false))
    ) {
      present.push(name);
    }
  }
  return present;
});

interface RenderSet {
  readonly store: string;
  readonly custom: ReadonlyArray<string>;
  /** Custom skills rendered before that are no longer in the store. */
  readonly stale: ReadonlyArray<string>;
}

/** Copies one custom skill unless the home's `SKILL.md` already matches; the copy is renamed in. */
const writeCustomSkill = Effect.fn("SkillRender.writeCustomSkill")(function* (
  source: string,
  target: string,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const wanted = yield* fs.readFileString(path.join(source, SKILL_DOCUMENT));
  const current = yield* fs
    .readFileString(path.join(target, SKILL_DOCUMENT))
    .pipe(Effect.orElseSucceed((): string | undefined => undefined));
  if (current === wanted) return;
  const staged = path.join(path.dirname(target), `.${path.basename(target)}.noli-copy`);
  yield* fs.remove(staged, { recursive: true, force: true });
  yield* fs.copy(source, staged);
  yield* fs.remove(target, { recursive: true, force: true });
  yield* fs.rename(staged, target);
});

/** Writes the skills into one home's skills directory, leaving out those `disabledSkills` names. */
const writeSkills = Effect.fn("SkillRender.writeSkills")(function* (
  skillsDirectory: string,
  set: RenderSet,
  disabledSkills: ReadonlyArray<string>,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  yield* fs.makeDirectory(skillsDirectory, { recursive: true });
  for (const name of set.stale) {
    yield* fs.remove(path.join(skillsDirectory, name), { recursive: true, force: true });
  }
  for (const skill of BUNDLED_SKILLS) {
    const directory = path.join(skillsDirectory, skill.name);
    if (isSkillDisabled(disabledSkills, skill.name)) {
      yield* fs.remove(directory, { recursive: true, force: true });
      continue;
    }
    const filePath = path.join(directory, SKILL_DOCUMENT);
    const current = yield* fs
      .readFileString(filePath)
      .pipe(Effect.orElseSucceed((): string | undefined => undefined));
    if (current !== skill.contents) {
      yield* writeFileStringAtomically({ filePath, contents: skill.contents });
    }
  }
  for (const name of set.custom) {
    const directory = path.join(skillsDirectory, name);
    if (isSkillDisabled(disabledSkills, name)) {
      yield* fs.remove(directory, { recursive: true, force: true });
      continue;
    }
    yield* writeCustomSkill(path.join(set.store, name), directory);
  }
});

/** The directories directly under `root`: one per Antigravity profile or OpenCode instance. */
const subdirectories = Effect.fn("SkillRender.subdirectories")(function* (root: string) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const entries = yield* fs
    .readDirectoryEntries(root)
    .pipe(Effect.orElseSucceed((): ReadonlyArray<FileSystem.DirectoryEntry> => []));
  return entries
    .filter((entry) => entry.type === "Directory")
    .map((entry) => path.join(root, entry.name));
});

/**
 * Renders bundled and custom skills into every managed home that exists or is shared, and takes
 * out custom skills the store no longer has.
 */
export const renderSkills = Effect.fn("SkillRender.render")(function* (
  stateDir: string,
  disabledSkills: ReadonlyArray<string>,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const manifestPath = path.join(skillsStateDirectory(path, stateDir), "rendered.json");
  const previous = yield* fs.readFileString(manifestPath).pipe(
    Effect.map((text) => decodeManifest(text)),
    Effect.map((decoded) => (decoded._tag === "Some" ? decoded.value : [])),
    Effect.orElseSucceed((): ReadonlyArray<string> => []),
  );
  const custom = yield* readCustomSkillNames(stateDir);
  const bundled = new Set(BUNDLED_SKILLS.map((skill) => skill.name.toLowerCase()));
  const set: RenderSet = {
    store: customSkillsDirectory(path, stateDir),
    custom,
    stale: previous.filter((name) => !custom.includes(name) && !bundled.has(name.toLowerCase())),
  };
  yield* writeSkills(path.join(claudeManagedHome(path, stateDir), "skills"), set, []);
  yield* writeSkills(path.join(codexManagedSharedHome(path, stateDir), "skills"), set, []);
  for (const instance of yield* subdirectories(opencodeManagedHomes(path, stateDir))) {
    yield* writeSkills(opencodeSkillsPath(path, path.join(instance, "config")), set, []);
  }
  for (const profile of yield* subdirectories(antigravityManagedProfiles(path, stateDir))) {
    yield* writeSkills(antigravitySkillsPath(path, profile), set, disabledSkills);
  }
  if (previous.length !== custom.length || previous.some((name, i) => name !== custom[i])) {
    yield* writeFileStringAtomically({ filePath: manifestPath, contents: encodeManifest(custom) });
  }
});

/**
 * Renders into one Antigravity profile as it is prepared, so a profile created after a skill was
 * installed still gets it. Profiles live at `<stateDir>/providers/antigravity/<key>`; a profile
 * elsewhere gets the bundled skills only.
 */
export const renderAntigravityProfileSkills = Effect.fn("SkillRender.renderAntigravityProfile")(
  function* (profileDirectory: string, disabledSkills: ReadonlyArray<string>) {
    const path = yield* Path.Path;
    const profile = path.resolve(profileDirectory);
    const stateDir = path.resolve(profile, "..", "..", "..");
    const managed = antigravityManagedProfiles(path, stateDir) === path.dirname(profile);
    const set: RenderSet = managed
      ? {
          store: customSkillsDirectory(path, stateDir),
          custom: yield* readCustomSkillNames(stateDir),
          stale: [],
        }
      : { store: "", custom: [], stale: [] };
    yield* writeSkills(antigravitySkillsPath(path, profile), set, disabledSkills);
  },
);

// OpenCode 2.5.1 reads `skills/` under each config directory; with project config off the only one
// is `$XDG_CONFIG_HOME/opencode`, which each instance points at its own `config`.
const opencodeSkillsPath = (path: Path.Path, configDirectory: string) =>
  path.join(configDirectory, "opencode", "skills");

/**
 * Renders into one OpenCode instance as its driver creates the home, so an account added while
 * the server runs gets the skills. Disabled skills keep their files: the adapter hides them per
 * session. A config directory outside the managed homes gets the bundled skills only.
 */
export const renderOpenCodeInstanceSkills = Effect.fn("SkillRender.renderOpenCodeInstance")(
  function* (configDirectory: string) {
    const path = yield* Path.Path;
    const instance = path.resolve(configDirectory, "..");
    const stateDir = path.resolve(instance, "..", "..", "..");
    const managed = opencodeManagedHomes(path, stateDir) === path.dirname(instance);
    const set: RenderSet = managed
      ? {
          store: customSkillsDirectory(path, stateDir),
          custom: yield* readCustomSkillNames(stateDir),
          stale: [],
        }
      : { store: "", custom: [], stale: [] };
    yield* writeSkills(opencodeSkillsPath(path, configDirectory), set, []);
  },
);
