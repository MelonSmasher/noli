import { describe, expect, it } from "@effect/vitest";

import * as DockerBuildKit from "./DockerBuildKit.ts";

const varint = (value: number) => {
  const bytes: Array<number> = [];
  let rest = value;
  while (rest > 127) {
    bytes.push((rest % 128) | 128);
    rest = Math.floor(rest / 128);
  }
  bytes.push(rest);
  return Buffer.from(bytes);
};
const bytes = (field: number, data: Buffer) =>
  Buffer.concat([varint(field * 8 + 2), varint(data.length), data]);
const str = (field: number, value: string) => bytes(field, Buffer.from(value));
const attrs = (field: number, map: Record<string, string>) =>
  Object.entries(map).map(([key, value]) =>
    bytes(field, Buffer.concat([str(1, key), str(2, value)])),
  );
const exporter = (type: string, map: Record<string, string>) =>
  bytes(13, Buffer.concat([str(1, type), ...attrs(2, map)]));

/** A `SolveRequest` the way buildx sends it: the deprecated exporter fields and `Exporters` both. */
const solveMessage = (
  options: {
    readonly exporters?: ReadonlyArray<readonly [string, Record<string, string>]>;
    readonly cacheExports?: ReadonlyArray<string>;
    readonly frontendAttrs?: Record<string, string>;
  } = {},
) => {
  const exporters = options.exporters ?? [["moby", { name: "app:1,app:latest", push: "false" }]];
  const [first] = exporters;
  return Buffer.concat([
    str(1, "ref-1"),
    ...(first === undefined ? [] : [str(3, first[0]), ...attrs(4, first[1])]),
    str(5, "session-1"),
    ...attrs(7, options.frontendAttrs ?? {}),
    bytes(8, Buffer.concat((options.cacheExports ?? []).map((type) => bytes(4, str(1, type))))),
    str(9, "network.host"),
    ...exporters.map(([type, map]) => exporter(type, map)),
  ]);
};
const solve = (options?: Parameters<typeof solveMessage>[0]) =>
  DockerBuildKit.decodeSolveRequest(solveMessage(options));

describe("DockerBuildKit Solve checks", () => {
  it("reads what the checks need, names comma-joined and sessions shared by name", () => {
    const decoded = solve({ frontendAttrs: { "local-sessionid:context": "shared-1" } });
    expect(decoded).toMatchObject({ ref: "ref-1", entitlements: ["network.host"] });
    expect(DockerBuildKit.solveImageNames(decoded)).toEqual(["app:1", "app:latest"]);
    expect(DockerBuildKit.solveSessions(decoded)).toEqual(["session-1", "shared-1"]);
    expect(DockerBuildKit.solveOutputRefusal(decoded)).toBeNull();
  });

  it.each([
    // `--push`, `type=registry` and `push=1` all arrive as the image exporter's push attr.
    [[["moby", { push: "true" }]], [], "pushing"],
    [[["moby", { push: "1" }]], [], "pushing"],
    [[["moby", { "push-by-digest": "true" }]], [], "pushing"],
    [[["registry", {}]], [], "registry build output"],
    [[["local", {}]], ["registry"], "cache to registry"],
    [[["oci", {}]], ["inline", "local"], null],
    [[["moby", { push: "False" }]], [], null],
  ] as const)("outputs %j with cache %j", (exporters, cacheExports, refusal) => {
    const result = DockerBuildKit.solveOutputRefusal(solve({ exporters, cacheExports }));
    if (refusal === null) expect(result).toBeNull();
    else expect(result).toContain(refusal);
  });

  it("takes the names off the image exporter and keeps everything else", () => {
    const stripped = DockerBuildKit.decodeSolveRequest(
      DockerBuildKit.solveWithoutImageNames(
        solveMessage({ exporters: [["moby", { name: "app:1", push: "false" }]] }),
      ),
    );
    expect(stripped.exporters).toEqual([
      { type: "moby", attrs: { push: "false" } },
      { type: "moby", attrs: { push: "false" } },
    ]);
    expect(stripped).toMatchObject({ ref: "ref-1", session: "session-1" });
    expect(stripped.entitlements).toEqual(["network.host"]);
  });

  it("a late Allow once matches only the same program and frontend", () => {
    const identity = (...extra: ReadonlyArray<Buffer>) =>
      DockerBuildKit.solveIdentity(
        DockerBuildKit.decodeSolveRequest(Buffer.concat([solveMessage(), ...extra])),
      );
    const llb = (text: string) => bytes(2, Buffer.from(text));
    expect(identity(llb("a"))).toBe(identity(llb("a")));
    expect(identity(llb("a"))).not.toBe(identity(llb("b")));
    expect(identity()).not.toBe(identity(str(6, "gateway.v0")));
  });
});

describe("DockerBuildKit.BuildKitState", () => {
  const settled = (view: DockerBuildKit.BuildKitBuildView) =>
    view.state !== "unseen" && view.state !== "held";

  it("a call waits with its held build, and a refused build refuses it at once", async () => {
    const state = new DockerBuildKit.BuildKitState();
    const signal = new AbortController().signal;
    expect(state.begin("thread-a", "ref-1", [])).toBeNull();
    const waiting = state.wait("thread-a", "ref-1", 0, signal, settled);
    state.pass("ref-1");
    await expect(waiting).resolves.toMatchObject({ state: "passed" });

    expect(state.begin("thread-a", "ref-2", [])).toBeNull();
    state.refuse("ref-2", "Noli: declined.");
    await expect(state.wait("thread-a", "ref-2", 0, signal, settled)).resolves.toEqual({
      state: "refused",
      message: "Noli: declined.",
    });
  });

  it("binds refs and sessions to the thread that named them first", async () => {
    const state = new DockerBuildKit.BuildKitState();
    const close = () => undefined;
    expect(state.openSession("thread-a", "session-a", close)).toBeNull();
    expect(state.begin("thread-b", "ref-b", ["session-a"])).toContain("another thread");
    expect(state.openSession("thread-b", "session-a", close)).toContain("another thread");
    expect(state.begin("thread-a", "ref-a", ["session-a"])).toBeNull();
    await expect(
      state.wait("thread-b", "ref-a", 0, new AbortController().signal, settled),
    ).resolves.toEqual({ state: "foreign" });
    state.closeSession("session-a", close);
  });
});
