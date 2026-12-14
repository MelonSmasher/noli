// oxlint-disable effecttsgo/node-builtin-import -- The injected download writes its file with node:fs.
import * as NodeFSP from "node:fs/promises";

import * as NodeServices from "@effect/platform-node/NodeServices";
import { expect, it } from "@effect/vitest";
import type { SkillOperation, SkillsState } from "@noli/contracts";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Stream from "effect/Stream";

import * as ServerConfig from "../config.ts";
import { BUNDLED_SKILLS } from "../provider/bundledSkillTexts.ts";
import * as ProviderRegistryMock from "../provider/testUtils/providerRegistryMock.ts";
import { ServerSettingsService } from "../serverSettings.ts";
import * as Skills from "./Skills.ts";

const LINK = "https://example.invalid/SKILL.md";
const skillText = (name: string) => `---\nname: ${name}\ndescription: Test skill\n---\nSteps.\n`;

/** A download that waits for `gate`, then delivers `contents` as a lone `SKILL.md`. */
const gatedDownload = (gate: Deferred.Deferred<void>, contents: string): Skills.SkillsOptions => ({
  fetchLink: (url, destination) =>
    Deferred.await(gate).pipe(
      Effect.andThen(Effect.promise(() => NodeFSP.writeFile(destination, contents))),
      Effect.as({ chain: [url], contentDisposition: null }),
    ),
});

const dependencies = (baseDir: string) =>
  Layer.mergeAll(
    ServerConfig.layerTest(process.cwd(), baseDir),
    ServerSettingsService.layerTest(),
    ProviderRegistryMock.layer([]),
  ).pipe(Layer.provideMerge(NodeServices.layer));

/** Runs `use` against a service started over `baseDir`; leaving it is a server shutdown. */
const withSkills = <A, E>(
  baseDir: string,
  options: Skills.SkillsOptions,
  use: (
    skills: Skills.Skills["Service"],
    config: ServerConfig.ServerConfig["Service"],
  ) => Effect.Effect<A, E, FileSystem.FileSystem | Path.Path>,
) =>
  Effect.scoped(
    Effect.gen(function* () {
      const skills = yield* Skills.make(options);
      return yield* use(skills, yield* ServerConfig.ServerConfig);
    }),
  ).pipe(Effect.provide(dependencies(baseDir)));

const stateWhere = (skills: Skills.Skills["Service"], found: (state: SkillsState) => boolean) =>
  skills.state.pipe(
    Stream.filter(found),
    Stream.runHead,
    Effect.map((state) => Option.getOrThrow(state)),
  );

const operationIn = (state: SkillsState, id: string) =>
  state.operations.find((operation) => operation.id === id);

const finished = (skills: Skills.Skills["Service"], id: string) =>
  stateWhere(skills, (state) => {
    const operation = operationIn(state, id);
    return operation?.state === "succeeded" || operation?.state === "failed";
  }).pipe(Effect.map((state) => operationIn(state, id)!));

const install = (skills: Skills.Skills["Service"], operationId?: string) =>
  skills.install({
    source: { _tag: "link", url: LINK },
    trust: true,
    ...(operationId === undefined ? {} : { operationId }),
  });

it.layer(NodeServices.layer)("Skills", (it) => {
  it.effect(
    "answers an install once it is recorded, before the download, and dedupes repeats",
    () =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const baseDir = yield* fs.makeTempDirectoryScoped({ prefix: "noli-skills-" });
        const gate = yield* Deferred.make<void>();
        yield* withSkills(baseDir, gatedDownload(gate, skillText("my-skill")), (skills, config) =>
          Effect.gen(function* () {
            const accepted = yield* install(skills, "client-1");
            expect(accepted).toMatchObject({ kind: "install", state: "pending", name: null });
            const journal = yield* fs.readFileString(
              path.join(config.stateDir, "skills", "operations.json"),
            );
            expect(journal).toContain('"client-1"');

            expect((yield* install(skills)).id).toBe("client-1");
            expect((yield* install(skills, "client-1")).id).toBe("client-1");

            yield* Deferred.succeed(gate, undefined);
            expect(yield* finished(skills, "client-1")).toMatchObject({
              state: "succeeded",
              name: "my-skill",
            });
            const listed = yield* stateWhere(skills, () => true);
            expect(listed.skills.find((skill) => skill.name === "my-skill")).toMatchObject({
              source: "custom",
              enabled: true,
              removable: true,
            });
            expect(
              listed.operations.filter((operation) => operation.kind === "install"),
            ).toHaveLength(1);
            const claudeCopy = path.join(
              config.stateDir,
              "providers",
              "claude",
              "home",
              "skills",
              "my-skill",
              "SKILL.md",
            );
            expect(yield* fs.readFileString(claudeCopy)).toBe(skillText("my-skill"));

            const removal = yield* skills.remove({ name: "my-skill" });
            expect(yield* finished(skills, removal.id)).toMatchObject({ state: "succeeded" });
            const after = yield* stateWhere(skills, () => true);
            expect(after.skills.some((skill) => skill.name === "my-skill")).toBe(false);
            expect(yield* fs.exists(claudeCopy)).toBe(false);
          }),
        );
      }),
  );

  it.effect(
    "turns an install a restart interrupted into a visible failure and never replays it",
    () =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const baseDir = yield* fs.makeTempDirectoryScoped({ prefix: "noli-skills-" });
        const never = yield* Deferred.make<void>();
        const accepted: SkillOperation = yield* withSkills(
          baseDir,
          gatedDownload(never, skillText("my-skill")),
          (skills) =>
            Effect.gen(function* () {
              const operation = yield* install(skills);
              yield* stateWhere(
                skills,
                (state) => operationIn(state, operation.id)?.state === "running",
              );
              return operation;
            }),
        );

        let downloads = 0;
        const counting: Skills.SkillsOptions = {
          fetchLink: () =>
            Effect.sync(() => {
              downloads += 1;
            }).pipe(Effect.andThen(Effect.die("replayed"))),
        };
        const recovered = yield* withSkills(baseDir, counting, (skills) =>
          stateWhere(skills, () => true),
        );
        expect(operationIn(recovered, accepted.id)).toMatchObject({
          state: "failed",
          message: Skills.RESTART_MESSAGE,
        });
        expect(downloads).toBe(0);
      }),
  );

  it.effect("never installs over or deletes a bundled skill", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const baseDir = yield* fs.makeTempDirectoryScoped({ prefix: "noli-skills-" });
      const bundled = BUNDLED_SKILLS[0]!.name;
      const gate = yield* Deferred.make<void>();
      yield* Deferred.succeed(gate, undefined);
      yield* withSkills(baseDir, gatedDownload(gate, skillText(bundled)), (skills, config) =>
        Effect.gen(function* () {
          const refused = yield* skills.remove({ name: bundled }).pipe(Effect.flip);
          expect(refused).toMatchObject({ _tag: "SkillsError", code: "bundled" });

          const operation = yield* install(skills);
          const outcome = yield* finished(skills, operation.id);
          expect(outcome).toMatchObject({ state: "failed", name: bundled });
          expect(outcome.message).toContain("comes with Noli");
          expect(yield* fs.exists(path.join(config.stateDir, "skills", "custom", bundled))).toBe(
            false,
          );
          const listed = yield* stateWhere(skills, () => true);
          expect(listed.skills.find((skill) => skill.name === bundled)).toMatchObject({
            source: "bundled",
            removable: false,
          });
        }),
      );
    }),
  );
});
