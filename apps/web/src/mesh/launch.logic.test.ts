import { describe, expect, it, vi } from "vite-plus/test";

import {
  type LaunchMeshServers,
  pairedMachinesShown,
  rememberLaunchServer,
  skippedAtLaunch,
  waitsForLaunchServers,
  waitUntilShown,
} from "./launch.logic";

describe("a launch waiting for paired machines", () => {
  it.each<[string, LaunchMeshServers, ReadonlyArray<string>, boolean, boolean]>([
    ["shows once a machine reached last time is registered", { box: {} }, ["box"], true, true],
    ["waits for a machine reached last time", { box: {} }, [], true, false],
    ["waits for the threads of every registered machine", { box: {} }, ["box"], false, false],
    ["does not wait for a machine often offline", { laptop: { alwaysOn: false } }, [], true, true],
  ])("%s", (_case, launchServers, registered, shellsBootstrapped, shown) => {
    expect(
      pairedMachinesShown({ launchServers, registered: new Set(registered), shellsBootstrapped }),
    ).toBe(shown);
  });

  it("holds the splash only for a machine that is not often offline", () => {
    expect(waitsForLaunchServers({})).toBe(false);
    expect(waitsForLaunchServers({ laptop: { alwaysOn: false } })).toBe(false);
    expect(waitsForLaunchServers({ laptop: { alwaysOn: false }, box: {} })).toBe(true);
  });

  it("waits for a machine often offline only when the launch opens one of its threads", () => {
    const meshEnvironments = [
      ["environment-laptop", "laptop"],
      ["environment-box", "box"],
    ] as const;
    const launchServers = { laptop: { alwaysOn: false }, box: {} };
    expect(skippedAtLaunch(meshEnvironments, launchServers, undefined)).toEqual(
      new Set(["environment-laptop"]),
    );
    expect(skippedAtLaunch(meshEnvironments, launchServers, "environment-laptop")).toEqual(
      new Set(),
    );
  });

  it("keeps an unknown uptime through storage, and writes nothing when nothing changed", () => {
    const servers = rememberLaunchServer({}, "box", undefined);
    expect(JSON.parse(JSON.stringify(servers))).toEqual({ box: {} });
    expect(rememberLaunchServer(servers, "box", undefined)).toBe(servers);
  });
});

describe("the launch wait", () => {
  it("releases when the paired machines show, and at the cap when they never do", async () => {
    vi.useFakeTimers();
    try {
      let report: (shown: boolean) => void = () => {};
      const unsubscribe = vi.fn();
      const shown = waitUntilShown((onChange) => {
        report = onChange;
        return unsubscribe;
      }, 5_000);
      report(false);
      report(true);
      const release = await shown;
      expect(vi.getTimerCount()).toBe(0);
      release();
      expect(unsubscribe).toHaveBeenCalledTimes(1);

      const capped = waitUntilShown(() => () => {}, 5_000);
      vi.advanceTimersByTime(5_000);
      await capped;
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });
});
