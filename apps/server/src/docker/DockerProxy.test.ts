import { describe, expect, it } from "@effect/vitest";

import { dockerAgentEnvironment, normalizeImageReference } from "./DockerProxy.ts";

describe("normalizeImageReference", () => {
  it.each([
    // The CLI sends every spelling of `alpine` this way; Testcontainers sends names as written.
    ["docker.io/library/alpine", "latest", "alpine:latest"],
    ["alpine:3.20", "", "alpine:3.20"],
    ["testcontainers/ryuk", "0.14.0", "testcontainers/ryuk:0.14.0"],
    ["tianon/true:latest", "oci", "tianon/true:oci"],
    ["ghcr.io/org/app", "1", "ghcr.io/org/app:1"],
    ["localhost:5000/app", "dev", "localhost:5000/app:dev"],
    ["docker.io/tianon/sleeping-beauty", "sha256:1b19", "tianon/sleeping-beauty@sha256:1b19"],
    // Neither a tag nor a digest: every tag, which can't be keyed before Docker applies them.
    ["docker.io/tianon/true", "", null],
  ] as const)("%s + %s", (fromImage, tag, expected) => {
    expect(normalizeImageReference(fromImage, tag)).toBe(expected);
  });
});

describe("dockerAgentEnvironment", () => {
  it("gives Ryuk the thread's socket where the engine forwards it, and turns it off elsewhere", () => {
    expect(dockerAgentEnvironment("linux", "/run/t.sock")).toEqual({
      DOCKER_HOST: "unix:///run/t.sock",
      TESTCONTAINERS_DOCKER_SOCKET_OVERRIDE: "/run/t.sock",
      TESTCONTAINERS_RYUK_CONTAINER_PRIVILEGED: "false",
    });
    expect(dockerAgentEnvironment("orbstack", "/tmp/t.sock")).toEqual({
      DOCKER_HOST: "unix:///tmp/t.sock",
      TESTCONTAINERS_RYUK_DISABLED: "true",
    });
  });
});
