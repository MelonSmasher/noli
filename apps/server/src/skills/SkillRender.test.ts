import * as NodeServices from "@effect/platform-node/NodeServices";
import { expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";

import { BUNDLED_SKILLS } from "../provider/bundledSkillTexts.ts";
import {
  renderAntigravityProfileSkills,
  renderOpenCodeInstanceSkills,
  renderSkills,
} from "./SkillRender.ts";

const SKILL = "---\nname: my-skill\ndescription: Mine\n---\nDo the thing.\n";

it.layer(NodeServices.layer)("skill rendering", (it) => {
  it.effect(
    "copies custom skills into every home, including OpenCode instances and an Antigravity profile made later, and removes them again",
    () =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const stateDir = yield* fs.makeTempDirectoryScoped({ prefix: "noli-skill-render-" });
        const custom = path.join(stateDir, "skills", "custom", "my-skill");
        yield* fs.makeDirectory(path.join(custom, "scripts"), { recursive: true });
        yield* fs.writeFileString(path.join(custom, "SKILL.md"), SKILL);
        yield* fs.writeFileString(path.join(custom, "scripts", "run.sh"), "echo hi\n");
        const claude = path.join(stateDir, "providers", "claude", "home", "skills");
        const codex = path.join(stateDir, "providers", "codex", "home", "skills");
        // OpenCode 2.5.1 lists skills from `$XDG_CONFIG_HOME/opencode/skills`; the instance sets it to `config`.
        const opencode = path.join(
          stateDir,
          "providers",
          "opencode",
          "instance-1",
          "config",
          "opencode",
          "skills",
        );
        yield* fs.makeDirectory(path.join(stateDir, "providers", "opencode", "instance-1"), {
          recursive: true,
        });
        const read = (root: string, file: string) =>
          fs.readFileString(path.join(root, file)).pipe(Effect.orElseSucceed(() => null));

        yield* renderSkills(stateDir, []);
        for (const root of [claude, codex, opencode]) {
          expect(yield* read(root, "my-skill/SKILL.md")).toBe(SKILL);
          expect(yield* read(root, "my-skill/scripts/run.sh")).toBe("echo hi\n");
          expect(yield* read(root, `${BUNDLED_SKILLS[0]!.name}/SKILL.md`)).toBe(
            BUNDLED_SKILLS[0]!.contents,
          );
        }

        // A profile created after the install is prepared through its own render.
        const profile = path.join(stateDir, "providers", "antigravity", "profile-key");
        yield* fs.makeDirectory(profile, { recursive: true });
        yield* renderAntigravityProfileSkills(profile, []);
        const antigravity = path.join(profile, "config", "skills");
        expect(yield* read(antigravity, "my-skill/SKILL.md")).toBe(SKILL);
        expect(yield* read(antigravity, `${BUNDLED_SKILLS[0]!.name}/SKILL.md`)).toBe(
          BUNDLED_SKILLS[0]!.contents,
        );

        // An OpenCode instance created after the install renders when its driver makes the home.
        const lateConfig = path.join(stateDir, "providers", "opencode", "instance-2", "config");
        yield* renderOpenCodeInstanceSkills(lateConfig);
        const lateSkills = path.join(lateConfig, "opencode", "skills");
        expect(yield* read(lateSkills, "my-skill/SKILL.md")).toBe(SKILL);
        expect(yield* read(lateSkills, `${BUNDLED_SKILLS[0]!.name}/SKILL.md`)).toBe(
          BUNDLED_SKILLS[0]!.contents,
        );

        // Disabled: Claude, Codex and OpenCode hide it per session, so only Antigravity loses the files.
        yield* renderSkills(stateDir, ["My-Skill"]);
        expect(yield* read(claude, "my-skill/SKILL.md")).toBe(SKILL);
        expect(yield* read(codex, "my-skill/SKILL.md")).toBe(SKILL);
        expect(yield* read(opencode, "my-skill/SKILL.md")).toBe(SKILL);
        expect(yield* fs.exists(path.join(antigravity, "my-skill"))).toBe(false);

        yield* renderSkills(stateDir, []);
        expect(yield* read(antigravity, "my-skill/SKILL.md")).toBe(SKILL);

        // Deleted from the store: every home loses its copy, bundled skills stay.
        yield* fs.remove(custom, { recursive: true });
        yield* renderSkills(stateDir, []);
        for (const root of [claude, codex, opencode, antigravity]) {
          expect(yield* fs.exists(path.join(root, "my-skill"))).toBe(false);
          expect(yield* read(root, `${BUNDLED_SKILLS[0]!.name}/SKILL.md`)).toBe(
            BUNDLED_SKILLS[0]!.contents,
          );
        }
      }),
  );
});
