import { DEFAULT_DOCKER_CLEANUP_RULES } from "@noli/contracts";
import { describe, expect, it } from "@effect/vitest";

import {
  dockerDeletionFate,
  dockerFateKey,
  dockerFateRules,
  parseDockerFateKey,
  type DockerFate,
  type DockerFateKind,
} from "./fate.ts";

describe("dockerDeletionFate", () => {
  it("reads back every fate a select can write", () => {
    const cases: ReadonlyArray<readonly [DockerFateKind, DockerFate]> = [
      ["containers", { kind: "with-thread" }],
      ["containers", { kind: "project" }],
      ["networks", { kind: "project" }],
      ["volumes", { kind: "after", days: 7 }],
      ["volumes", { kind: "with-thread" }],
      ["images", { kind: "project" }],
      ["images", { kind: "after", days: 30 }],
    ];
    for (const [kind, fate] of cases) {
      const rules = { ...DEFAULT_DOCKER_CLEANUP_RULES, ...dockerFateRules(kind, fate) };
      expect(dockerDeletionFate(rules, kind)).toEqual(fate);
      expect(parseDockerFateKey(dockerFateKey(fate))).toEqual(fate);
    }
  });
});
