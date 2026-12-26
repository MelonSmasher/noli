import { describe, expect, it } from "@effect/vitest";
import {
  DOCKER_CLEANUP_DEFAULT_KINDS,
  ProjectId,
  ThreadId,
  type DockerCleanupKind,
  type DockerCleanupPreset,
} from "@noli/contracts";

import { DockerCleanupPlans, planDockerCleanup } from "./DockerCleanup.ts";
import { dockerEntryKey, type DockerEntry } from "./DockerInventory.ts";
import { dockerRowKey, type DockerResourceRow } from "./DockerResources.ts";

const project = ProjectId.make("project-a");
const thread = ThreadId.make("thread-a");
const threadOwner = { kind: "thread", threadId: thread, projectId: project } as const;

const row = (entry: DockerEntry, fields: Partial<DockerResourceRow> = {}): DockerResourceRow => ({
  engineId: "engine",
  kind: entry.kind,
  dockerId: entry.id,
  createdAtMs: entry.createdAtMs,
  owner: entry.owner.kind === "project" ? entry.owner : threadOwner,
  origin: "agent",
  adopted: false,
  shared: false,
  keep: null,
  stoppedBy: null,
  removeAfterMs: null,
  tags: entry.tags ?? [],
  startChecked: false,
  bindRoots: [],
  intermediates: [],
  updatedAtMs: 1,
  ...fields,
});

const entry = (
  kind: DockerEntry["kind"],
  id: string,
  fields: Partial<DockerEntry> = {},
): DockerEntry => ({
  kind,
  id,
  name: id,
  createdAtMs: 1,
  owner: threadOwner,
  attribution: "proxy",
  keep: false,
  rev: 1,
  ...fields,
});

function plan(
  entries: ReadonlyArray<readonly [DockerEntry, Partial<DockerResourceRow>?]>,
  options: {
    readonly preset?: DockerCleanupPreset;
    readonly kinds?: ReadonlyArray<DockerCleanupKind>;
    readonly toggled?: ReadonlyArray<string>;
  } = {},
) {
  const preset = options.preset ?? "prune";
  const rows = new Map(
    entries
      .filter(([each]) => each.owner.kind !== "user")
      .map(([each, fields]) => [dockerRowKey(each.kind, each.id), row(each, fields)] as const),
  );
  const draft = planDockerCleanup({
    entries: entries.map(([each]) => each),
    rows,
    sizes: new Map([[dockerEntryKey("image", "img-old"), 100]]),
    preset,
    removes: (each) =>
      preset === "prune" ? each.owner.kind === "thread" : each.owner.kind !== "user",
    kinds: new Set(options.kinds ?? DOCKER_CLEANUP_DEFAULT_KINDS),
    toggled: new Set(options.toggled ?? []),
    yours: true,
    projectInScope: preset === "prune" ? () => true : null,
  });
  return {
    draft,
    picked: Object.fromEntries(
      draft.candidates.map((candidate) => [
        candidate.entry.id,
        `${candidate.category}${candidate.selected ? "" : " (unticked)"}`,
      ]),
    ),
    skipped: Object.fromEntries(
      draft.skipped.map((skipped) => [`${skipped.reason}:${skipped.kind}`, skipped.count]),
    ),
  };
}

describe("planDockerCleanup", () => {
  it("takes what a stopped container used only while that container goes too", () => {
    const stack = [
      [
        entry("container", "c-stopped", {
          state: "exited",
          networks: ["net"],
          mounts: ["data"],
          imageId: "img-old",
        }),
      ],
      [entry("network", "net")],
      [entry("volume", "data")],
      [entry("image", "img-old", { tags: ["app:old"] })],
      [entry("image", "img-dangling", { tags: [] })],
      [entry("container", "c-running", { state: "running", imageId: "img-live" })],
      [entry("image", "img-live", { tags: ["app:live"] })],
    ] as const;

    expect(plan(stack).picked).toEqual({
      "c-stopped": "stoppedContainers",
      net: "unusedNetworks",
      data: "unusedVolumes (unticked)",
      "img-dangling": "danglingImages",
      "img-old": "unusedImages",
    });
    expect(plan(stack).skipped).toEqual({ "inUse:container": 1, "inUse:image": 1 });
    // Without the stopped container, everything it uses is in use.
    expect(plan(stack, { kinds: ["unusedNetworks", "danglingImages"] }).picked).toEqual({
      "c-stopped": "stoppedContainers (unticked)",
      "img-dangling": "danglingImages",
    });
    expect(
      plan(stack, {
        toggled: [dockerEntryKey("volume", "data"), dockerEntryKey("image", "img-old")],
      }).picked,
    ).toMatchObject({ data: "unusedVolumes", "img-old": "unusedImages (unticked)" });
  });

  it("never prunes kept, waiting, shared or foreign-tagged items, project resources or yours", () => {
    const { picked, skipped, draft } = plan([
      [entry("volume", "kept"), { keep: "user" }],
      [entry("volume", "waiting"), { removeAfterMs: 5 }],
      [entry("image", "shared", { tags: [] }), { shared: true }],
      [entry("image", "retagged", { tags: ["app:dev", "yours:latest"] }), { tags: ["app:dev"] }],
      [entry("network", "project-net", { owner: { kind: "project", projectId: project } })],
      [entry("container", "yours", { owner: { kind: "user" }, state: "exited" })],
    ]);

    expect(picked).toEqual({});
    expect(skipped).toEqual({
      "kept:volume": 1,
      "waiting:volume": 1,
      "shared:image": 1,
      "otherTags:image": 1,
    });
    expect(draft.project).toEqual({ count: 1, bytes: 0 });
    expect(draft.yours?.map((item) => [item.entry.id, item.category])).toEqual([
      ["yours", "stoppedContainers"],
    ]);
  });

  it("lists a waiting removal unticked and a shared image in Clean up, project resources included", () => {
    expect(
      plan(
        [
          [entry("volume", "waiting"), { removeAfterMs: 5 }],
          [entry("image", "shared", { tags: [] }), { shared: true }],
          [entry("network", "project-net", { owner: { kind: "project", projectId: project } })],
        ],
        { preset: "cleanup" },
      ).picked,
    ).toEqual({
      waiting: "unusedVolumes (unticked)",
      shared: "danglingImages",
      "project-net": "unusedNetworks",
    });
  });
});

describe("DockerCleanupPlans", () => {
  const stored = { actor: "user", engineId: "engine", expiresAtMs: 1_000, items: [] };

  it("gives a plan once, only to the actor it was issued to, and not after it expires", () => {
    const plans = new DockerCleanupPlans();
    plans.issue("token", stored, 0);
    expect(plans.take("token", "agent:thread-a", 10)).toBe("notYours");
    expect(plans.take("token", "user", 10)).toBe(stored);
    expect(plans.take("token", "user", 10)).toBe("unknown");

    plans.issue("late", stored, 0);
    expect(plans.take("late", "user", 1_000)).toBe("expired");
  });
});
