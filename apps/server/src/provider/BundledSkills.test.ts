import * as NodeServices from "@effect/platform-node/NodeServices";
import { expect, it } from "@effect/vitest";
import { ProviderInstanceId } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";

import { renderSkills as renderBundledSkills } from "../skills/SkillRender.ts";
import { BUNDLED_SKILLS } from "./bundledSkillTexts.ts";
import { materializeCodexShadowHome, resolveCodexHomeLayout } from "./Drivers/CodexHomeLayout.ts";

it.layer(NodeServices.layer)("bundled skills", (it) => {
  it.effect(
    "write into every managed home, repair edits and leave Antigravity's disabled ones out",
    () =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const stateDir = yield* fs.makeTempDirectoryScoped({ prefix: "noli-bundled-skills-" });
        const profile = path.join(stateDir, "providers", "antigravity", "profile-key");
        yield* fs.makeDirectory(profile, { recursive: true });
        const roots = [
          path.join(stateDir, "providers", "claude", "home", "skills"),
          path.join(stateDir, "providers", "codex", "home", "skills"),
          path.join(profile, "config", "skills"),
        ];
        const council = BUNDLED_SKILLS.find((skill) => skill.name === "council")!;
        const read = (root: string, name: string) =>
          fs
            .readFileString(path.join(root, name, "SKILL.md"))
            .pipe(Effect.orElseSucceed(() => null));

        expect(BUNDLED_SKILLS.map((skill) => skill.name)).toEqual([
          "babysit-pr",
          "council",
          "file-pr",
          "full-send",
          "full-stop",
          "leaving-pr-comments",
          "modernize",
          "review-loop",
          "takeover",
        ]);
        yield* renderBundledSkills(stateDir, []);
        for (const root of roots) {
          for (const skill of BUNDLED_SKILLS) {
            // The harnesses index a skill by its frontmatter name, not its directory.
            expect(skill.contents.startsWith(`---\nname: ${skill.name}\n`)).toBe(true);
            expect(yield* read(root, skill.name)).toBe(skill.contents);
          }
        }

        // Each Codex account's shadow home links the shared skills directory.
        const layout = yield* resolveCodexHomeLayout(stateDir, ProviderInstanceId.make("codex"));
        yield* materializeCodexShadowHome(layout);
        expect(yield* read(path.join(layout.effectiveHomePath, "skills"), "council")).toBe(
          council.contents,
        );

        yield* fs.writeFileString(path.join(roots[0]!, "council", "SKILL.md"), "stale");
        yield* renderBundledSkills(stateDir, ["Council"]);
        // Claude and Codex hide a disabled skill per session, so their copies stay.
        expect(yield* read(roots[0]!, "council")).toBe(council.contents);
        expect(yield* read(roots[1]!, "council")).toBe(council.contents);
        expect(yield* fs.exists(path.join(roots[2]!, "council"))).toBe(false);
        expect(yield* read(roots[2]!, "review-loop")).not.toBeNull();

        yield* renderBundledSkills(stateDir, []);
        expect(yield* read(roots[2]!, "council")).toBe(council.contents);
      }),
  );
});
