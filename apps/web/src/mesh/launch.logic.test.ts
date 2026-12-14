import { describe, expect, it } from "vite-plus/test";

import {
  type LaunchMeshServers,
  pairedMachinesShown,
  rememberLaunchServer,
  waitsForLaunchServers,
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

  it("keeps an unknown uptime through storage, and writes nothing when nothing changed", () => {
    const servers = rememberLaunchServer({}, "box", undefined);
    expect(JSON.parse(JSON.stringify(servers))).toEqual({ box: {} });
    expect(rememberLaunchServer(servers, "box", undefined)).toBe(servers);
  });
});
