import { describe, expect, it } from "@effect/vitest";

import {
  dockerEndpointCandidates,
  dockerEngineProduct,
  dockerPipeCandidates,
  negotiateApiVersion,
  selectDockerEndpoint,
} from "./DockerEngine.ts";

describe("Docker engine discovery", () => {
  it("looks in DOCKER_HOST, then the context, then the known sockets, Unix sockets only", () => {
    const candidates = dockerEndpointCandidates({
      dockerHost: "unix:///run/user/1000/podman.sock",
      contextHost: "unix:///home/u/.colima/default/docker.sock",
      home: "/home/u",
      xdgRuntimeDir: "/run/user/1000",
    });
    expect(candidates).toEqual([
      { socketPath: "/run/user/1000/podman.sock", source: "env" },
      // The context names a known socket: it is listed once, where the context put it.
      { socketPath: "/home/u/.colima/default/docker.sock", source: "context" },
      { socketPath: "/var/run/docker.sock", source: "known" },
      { socketPath: "/run/user/1000/docker.sock", source: "known" },
      { socketPath: "/home/u/.docker/run/docker.sock", source: "known" },
      { socketPath: "/home/u/.orbstack/run/docker.sock", source: "known" },
    ]);

    // TCP and SSH endpoints never make Docker a second remote route.
    const remote = dockerEndpointCandidates({
      dockerHost: "tcp://10.0.0.2:2376",
      contextHost: "ssh://builder",
      home: "/Users/u",
      xdgRuntimeDir: undefined,
    });
    expect(remote.map(({ source }) => source)).toEqual(["known", "known", "known", "known"]);
  });

  it("looks for this machine's named pipes on Windows, and no other machine's", () => {
    const pipe = (name: string) => `\\\\.\\pipe\\${name}`;
    expect(
      dockerPipeCandidates({
        dockerHost: "npipe:////./pipe/podman",
        contextHost: "npipe:////./pipe/DockerDesktopLinuxEngine",
      }),
    ).toEqual([
      { socketPath: pipe("podman"), source: "env" },
      { socketPath: pipe("DockerDesktopLinuxEngine"), source: "context" },
      { socketPath: pipe("docker_engine"), source: "known" },
      { socketPath: pipe("dockerDesktopWindowsEngine"), source: "known" },
    ]);
    const remote = dockerPipeCandidates({
      dockerHost: "npipe:////builder/pipe/docker_engine",
      contextHost: "tcp://127.0.0.1:2375",
    });
    expect(remote.map(({ source }) => source)).toEqual(["known", "known", "known"]);
  });

  it("uses the setting even when its socket is missing, and otherwise the first found", () => {
    const found = [
      { socketPath: "/var/run/docker.sock", source: "known" as const },
      { socketPath: "/home/u/.colima/default/docker.sock", source: "known" as const },
    ];
    expect(selectDockerEndpoint("", found)).toEqual(found[0]);
    expect(selectDockerEndpoint("/home/u/.colima/default/docker.sock", found)).toEqual(found[1]);
    expect(selectDockerEndpoint("/gone.sock", found)).toEqual({
      socketPath: "/gone.sock",
      source: "setting",
    });
    expect(selectDockerEndpoint("", [])).toBeNull();
  });

  it("tells the engines apart from /info, as Ryuk and the socket rules need", () => {
    const info = (operatingSystem: string, name = "host") => ({
      operatingSystem,
      name,
      osType: "linux",
    });
    expect(dockerEngineProduct(info("Ubuntu 24.04.5 LTS"), "linux")).toBe("linux");
    expect(dockerEngineProduct(info("Docker Desktop"), "darwin")).toBe("desktop");
    // Docker Desktop for Linux is untested.
    expect(dockerEngineProduct(info("Docker Desktop"), "linux")).toBe("unknown");
    expect(dockerEngineProduct(info("Ubuntu 24.04 LTS", "colima"), "darwin")).toBe("colima");
    expect(dockerEngineProduct(info("OrbStack", "orbstack"), "darwin")).toBe("orbstack");
    expect(dockerEngineProduct(info("Alpine Linux"), "darwin")).toBe("unknown");
  });

  it("speaks an older daemon's API and never below a newer daemon's minimum", () => {
    expect(negotiateApiVersion({ apiVersion: "1.52", minApiVersion: "1.44" })).toBe("1.47");
    expect(negotiateApiVersion({ apiVersion: "1.43", minApiVersion: "1.12" })).toBe("1.43");
    expect(negotiateApiVersion({ apiVersion: "1.60", minApiVersion: "1.50" })).toBe("1.50");
  });
});
