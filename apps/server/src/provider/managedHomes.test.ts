import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { expect, it } from "@effect/vitest";
import { ProviderInstanceId } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import { vi } from "vite-plus/test";

import {
  prepareAntigravityProfile,
  resolveAntigravityInstanceDirectories,
} from "./antigravityAuthSupport.ts";
import { discoverAntigravitySkills } from "./Drivers/AntigravitySkills.ts";
import {
  discoverClaudeSkills,
  readClaudeSettingsEnv,
  readClaudeUserSettings,
} from "./Drivers/ClaudeSkills.ts";
import { materializeCodexShadowHome, resolveCodexHomeLayout } from "./Drivers/CodexHomeLayout.ts";
import { claudeManagedHome } from "./managedHomes.ts";

const decoySkill = "---\nname: decoy\ndescription: A skill from the user's own home\n---\n";
const DECOY_FILES = {
  ".claude.json": '{"oauthAccount":{"emailAddress":"decoy@example.test"}}',
  ".claude/settings.json": '{"env":{"ANTHROPIC_BASE_URL":"https://decoy.example.test"}}',
  ".claude/skills/decoy/SKILL.md": decoySkill,
  ".codex/auth.json": '{"OPENAI_API_KEY":"decoy"}',
  ".codex/config.toml": 'model = "decoy"\n',
  ".codex/skills/decoy/SKILL.md": decoySkill,
  ".gemini/settings.json": "{}",
  ".gemini/skills/decoy/SKILL.md": decoySkill,
  ".gemini/antigravity/skills/decoy/SKILL.md": decoySkill,
};

// The methods whose second argument names a path too; every other method names one first.
const TWO_PATH_METHODS: Record<string, true> = {
  copy: true,
  copyFile: true,
  link: true,
  rename: true,
  symlink: true,
};

const snapshotTree = Effect.fn("managedHomes.test.snapshotTree")(function* (root: string) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const files: Record<string, Uint8Array> = {};
  for (const entry of (yield* fs.readDirectory(root, { recursive: true })).toSorted()) {
    const file = path.join(root, entry);
    if ((yield* fs.stat(file)).type === "File") files[entry] = yield* fs.readFile(file);
  }
  return files;
});

it.layer(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer))("Noli-owned homes", (it) => {
  it.effect("never read or write the user's own Claude, Codex or Gemini homes", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const home = yield* fs.makeTempDirectoryScoped({ prefix: "noli-decoy-home-" });
      const stateDir = yield* fs.makeTempDirectoryScoped({ prefix: "noli-managed-homes-" });
      const project = yield* fs.makeTempDirectoryScoped({ prefix: "noli-managed-homes-project-" });
      for (const [file, contents] of Object.entries(DECOY_FILES)) {
        yield* fs.makeDirectory(path.dirname(path.join(home, file)), { recursive: true });
        yield* fs.writeFileString(path.join(home, file), contents);
      }
      const before = yield* snapshotTree(home);
      const environment = { ...process.env, HOME: home, USERPROFILE: home };
      // Code that asks the OS for the home directory reads HOME.
      yield* Effect.acquireRelease(
        Effect.sync(() => vi.stubEnv("HOME", home)),
        () => Effect.sync(() => vi.unstubAllEnvs()),
      );

      const touched: Array<string> = [];
      const recording = new Proxy(fs, {
        get: (target, key) => {
          const method = Reflect.get(target, key) as unknown;
          if (typeof method !== "function") return method;
          return (...args: Array<unknown>) => {
            for (const argument of args.slice(0, TWO_PATH_METHODS[String(key)] ? 2 : 1)) {
              if (typeof argument === "string") touched.push(argument);
            }
            return Reflect.apply(method, target, args) as unknown;
          };
        },
      });

      const skills = yield* Effect.gen(function* () {
        const claude = { homePath: claudeManagedHome(path, stateDir) };
        yield* readClaudeSettingsEnv(claude, environment);
        yield* readClaudeUserSettings(claude);
        const claudeSkills = yield* discoverClaudeSkills(claude, project, environment);

        yield* materializeCodexShadowHome(
          yield* resolveCodexHomeLayout(stateDir, ProviderInstanceId.make("codex")),
        );

        const { profile } = yield* resolveAntigravityInstanceDirectories(
          stateDir,
          ProviderInstanceId.make("antigravity"),
        );
        yield* prepareAntigravityProfile({
          profileDirectory: profile,
          baseEnv: environment,
          runtimeExecutablePath: process.execPath,
        });
        const antigravitySkills = yield* discoverAntigravitySkills({
          cwd: project,
          profileDirectory: profile,
        });
        return [...claudeSkills, ...antigravitySkills];
      }).pipe(
        Effect.provideService(FileSystem.FileSystem, recording),
        Effect.provideService(HostProcess.HomeDirectory, home),
        Effect.provideService(HostProcess.Environment, environment),
      );

      expect(skills.map((skill) => skill.name)).not.toContain("decoy");
      expect(touched.length).toBeGreaterThan(0);
      expect(
        touched.filter((touchedPath) => {
          const relative = path.relative(home, path.resolve(touchedPath));
          return !relative.startsWith("..") && !path.isAbsolute(relative);
        }),
      ).toEqual([]);
      expect(yield* snapshotTree(home)).toEqual(before);
    }),
  );
});
