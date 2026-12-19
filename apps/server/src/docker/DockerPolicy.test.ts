import { describe, expect, it } from "@effect/vitest";
import { DockerPolicy as DockerPolicySchema, ProjectId } from "@noli/contracts";
import * as Schema from "effect/Schema";

import * as DockerPolicy from "./DockerPolicy.ts";

const decodePolicy = Schema.decodeSync(DockerPolicySchema);
const policy = decodePolicy({
  projects: { "project-1": { rules: { capabilities: "allow" }, allowedBindRoots: ["/srv/data"] } },
});
const { rules, allowedBindRoots } = DockerPolicy.resolveDockerPolicy(
  policy,
  ProjectId.make("project-1"),
);

const context = (overrides: Partial<DockerPolicy.DockerPolicyContext> = {}) => ({
  rules,
  allowedRoots: ["/work/tree", "/work/project", ...allowedBindRoots],
  ownSocketPath: "/run/user/1000/noli-ab/d/thread.sock",
  engineSockets: new Set(["/var/run/docker.sock", "/run/docker.sock"]),
  // `/work/tree/link` is a symlink to /etc.
  resolvedPaths: new Map([["/work/tree/link", "/etc"]]),
  reachable: true,
  ...overrides,
});

const create = (host: Record<string, unknown>) => ({ Image: "alpine", HostConfig: host });

describe("DockerPolicy.evaluateContainerCreate", () => {
  it.each([
    ["a plain container", {}, "allow"],
    ["privileged", { Privileged: true }, "ask"],
    ["capabilities the project allows", { CapAdd: ["NET_ADMIN"] }, "allow"],
    ["the host's PID namespace", { PidMode: "host" }, "ask"],
    ["a bind in the worktree", { Binds: ["/work/tree/src:/src"] }, "allow"],
    [
      "a bind under an allowed root",
      { Mounts: [{ Type: "bind", Source: "/srv/data/x" }] },
      "allow",
    ],
    ["a bind that resolves outside", { Binds: ["/work/tree/link:/x"] }, "ask"],
    ["the engine's socket", { Binds: ["/var/run/docker.sock:/var/run/docker.sock"] }, "refuse"],
    ["the thread's own socket", { Binds: ["/run/user/1000/noli-ab/d/thread.sock:/s"] }, "allow"],
    ["a non-local volume driver", { VolumeDriver: "nfs" }, "ask"],
    ["a port on every address", { PortBindings: { "80/tcp": [{ HostIp: "0.0.0.0" }] } }, "ask"],
    ["a port with no address", { PortBindings: { "80/tcp": [{ HostIp: "" }] } }, "allow"],
    ["every port published", { PublishAllPorts: true }, "ask"],
  ] as const)("%s: %s", (_name, host, expected) => {
    expect(DockerPolicy.evaluateContainerCreate(create(host), context()).kind).toBe(expected);
  });

  it("a refused engine socket wins over what would only be asked", () => {
    const verdict = DockerPolicy.evaluateContainerCreate(
      create({ Privileged: true, Binds: ["/run/docker.sock:/d.sock"] }),
      context(),
    );
    expect(verdict).toMatchObject({ kind: "refuse", findings: [{ rule: "engineSocket" }] });
  });

  it("refuses an engine socket named through /var/run or /private/var/run", () => {
    const sockets = context({ engineSockets: new Set(["/run/containerd/containerd.sock"]) });
    for (const source of [
      "/var/run/containerd/containerd.sock",
      "/private/var/run/containerd/containerd.sock",
    ]) {
      expect(
        DockerPolicy.evaluateContainerCreate(create({ Binds: [`${source}:/c.sock`] }), sockets),
      ).toMatchObject({ kind: "refuse", findings: [{ rule: "engineSocket" }] });
    }
  });

  it("publishing asks only on a machine other hosts can reach", () => {
    const host = { PublishAllPorts: true };
    expect(
      DockerPolicy.evaluateContainerCreate(create(host), context({ reachable: false })).kind,
    ).toBe("allow");
  });

  it("records the roots binds were allowed under", () => {
    expect(
      DockerPolicy.evaluateContainerCreate(
        create({ Binds: ["/work/tree/a:/a", "/srv/data/b:/b"] }),
        context(),
      ),
    ).toEqual({ kind: "allow", bindRoots: ["/work/tree", "/srv/data"] });
  });
});

describe("DockerPolicy.bindPortsToLoopback", () => {
  it("binds no-address ports to loopback, and to ::1 only with a fixed host port", () => {
    const body = create({
      PortBindings: {
        "80/tcp": [{ HostIp: "", HostPort: "8080" }],
        "81/tcp": [{ HostPort: "0" }],
        "82/tcp": [{ HostIp: "10.0.0.2", HostPort: "82" }],
        "83/tcp": [{ HostPort: "9000-9010" }],
      },
    });
    expect(
      (DockerPolicy.bindPortsToLoopback(body, true) as { HostConfig: { PortBindings: unknown } })
        .HostConfig.PortBindings,
    ).toEqual({
      "80/tcp": [
        { HostIp: "127.0.0.1", HostPort: "8080" },
        { HostIp: "::1", HostPort: "8080" },
      ],
      "81/tcp": [{ HostIp: "127.0.0.1", HostPort: "0" }],
      "82/tcp": [{ HostIp: "10.0.0.2", HostPort: "82" }],
      "83/tcp": [{ HostIp: "127.0.0.1", HostPort: "9000-9010" }],
    });
  });
});

describe("DockerPolicy.resolveDockerPolicy", () => {
  it("a project's Refuse for bind mounts drops its allowed roots", () => {
    const refusing = decodePolicy({
      projects: { "project-1": { rules: { bindMounts: "refuse" }, allowedBindRoots: ["/srv"] } },
    });
    expect(
      DockerPolicy.resolveDockerPolicy(refusing, ProjectId.make("project-1")).allowedBindRoots,
    ).toEqual([]);
  });
});

describe("DockerPolicy.evaluateSolveEntitlements", () => {
  it("follows each entitlement's rule and refuses one no rule covers", () => {
    expect(
      DockerPolicy.evaluateSolveEntitlements(["network.host"], {
        ...rules,
        hostNamespaces: "allow",
      }),
    ).toEqual({ kind: "allow", bindRoots: [] });
    expect(DockerPolicy.evaluateSolveEntitlements(["security.insecure"], rules)).toMatchObject({
      kind: "ask",
      findings: [{ rule: "privileged" }],
    });
    expect(
      DockerPolicy.evaluateSolveEntitlements(["network.host", "some.future"], rules),
    ).toMatchObject({ kind: "refuse", findings: [{ rule: "entitlement" }] });
  });
});

describe("DockerPolicy.dockerContainerBreaks", () => {
  it("lists what an existing container's config breaks, leaving out what the rules allow", () => {
    const inspect = {
      HostConfig: {
        Privileged: true,
        CapAdd: ["NET_ADMIN"],
        Binds: ["/var/run/docker.sock:/var/run/docker.sock", "/work/tree/src:/src"],
      },
    };
    expect(DockerPolicy.dockerContainerBreaks(inspect, context())).toEqual([
      "run it privileged",
      "mount the Docker engine's socket /var/run/docker.sock",
    ]);
  });
});
