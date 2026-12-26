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
    // The CLI sends `--security-opt systempaths=unconfined` as emptied lists, and null without it.
    ["system paths unmasked", { MaskedPaths: [], ReadonlyPaths: [] }, "ask"],
    ["the default masked paths", { MaskedPaths: null, ReadonlyPaths: null }, "allow"],
    ["a custom seccomp profile", { SecurityOpt: ['seccomp={"defaultAction":"x"}'] }, "ask"],
    ["the default confinement", { SecurityOpt: ["seccomp=builtin", "no-new-privileges"] }, "allow"],
    ["another AppArmor profile", { SecurityOpt: ["apparmor=my-profile"] }, "ask"],
    ["Docker's AppArmor profile", { SecurityOpt: ["apparmor=docker-default"] }, "allow"],
    ["an SELinux type", { SecurityOpt: ["label=type:spc_t"] }, "ask"],
    ["an SELinux level", { SecurityOpt: ["label=level:s0:c100,c200"] }, "allow"],
    ["SELinux labels off", { SecurityOpt: ["disable"] }, "ask"],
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

describe("DockerPolicy on a Windows host", () => {
  const pipe = "\\\\.\\pipe\\docker_engine";
  const windows = (overrides: Partial<DockerPolicy.DockerPolicyContext> = {}) =>
    context({
      allowedRoots: ["C:\\work\\tree"],
      ownSocketPath: "",
      engineSockets: new Set(["C:\\Users\\me\\.docker\\run"]),
      resolvedPaths: new Map([
        ["C:\\work\\tree\\src", "C:\\work\\tree\\src"],
        ["/c/work/tree", "C:\\work\\tree"],
        ["C:\\work\\tree\\link", "C:\\Windows"],
        ["C:\\work\\trees", "C:\\work\\trees"],
        ["C:\\Users\\me\\.docker\\run\\x", "C:\\Users\\me\\.docker\\run\\x"],
      ]),
      windowsHost: true,
      ...overrides,
    });
  const bind = (Source: string, Type = "bind") => ({ Mounts: [{ Type, Source, Target: "/x" }] });

  it.each([
    ["a folder in the worktree", { Binds: ["C:\\work\\tree\\src:/src:ro"] }, "allow", null],
    ["the worktree as Git Bash spells it", { Binds: ["/c/work/tree:/src"] }, "allow", null],
    ["a named volume", { Binds: ["data:/data"] }, "allow", null],
    ["a tmpfs", bind("", "tmpfs"), "allow", null],
    ["a junction that leads outside", bind("C:\\work\\tree\\link"), "ask", "bindMounts"],
    ["a folder whose name only starts alike", bind("C:\\work\\trees"), "ask", "bindMounts"],
    ["one that couldn't be resolved", bind("C:\\work\\tree\\new"), "refuse", "unchecked"],
    ["the engine's pipe", { Binds: [`${pipe}:${pipe}`] }, "refuse", "engineSocket"],
    ["the engine's pipe as a bind", bind(pipe), "refuse", "engineSocket"],
    ["the engine's pipe as a pipe", bind(pipe, "npipe"), "refuse", "engineSocket"],
    ["the socket in the VM", bind("/var/run/docker.sock"), "refuse", "engineSocket"],
    [
      "a folder of engine sockets",
      bind("C:\\Users\\me\\.docker\\run\\x"),
      "refuse",
      "engineSocket",
    ],
    ["a path inside the VM", { Binds: ["/etc:/x"] }, "refuse", "unchecked"],
    ["a mount type Noli doesn't know", bind("C:\\", "cluster"), "refuse", "unchecked"],
    ["one that reads two ways", { Binds: ["x:/data"] }, "refuse", "unchecked"],
  ] as const)("%s: %s", (_name, host, kind, rule) => {
    // Even where every rule allows: these refusals aren't a rule's.
    const allowing = Object.fromEntries(Object.keys(rules).map((key) => [key, "allow"]));
    const verdict = DockerPolicy.evaluateContainerCreate(create(host), windows());
    expect(verdict.kind).toBe(kind);
    if (verdict.kind !== "allow") expect(verdict.findings[0]?.rule).toBe(rule);
    const lenient = windows({ rules: { ...rules, ...allowing } });
    expect(DockerPolicy.evaluateContainerCreate(create(host), lenient).kind).toBe(
      kind === "refuse" ? "refuse" : "allow",
    );
  });

  it("checks a container's folders again on every start, however Docker spells them now", () => {
    const sources = DockerPolicy.dockerContainerBindSources(
      {
        HostConfig: {
          Binds: ["/run/desktop/mnt/host/c/work/tree:/a", "C:\\work\\tree\\link:/b", "data:/c"],
          Mounts: [{ Type: "npipe", Source: pipe }],
        },
      },
      true,
    );
    const resolvedPaths = new Map([
      ["/run/desktop/mnt/host/c/work/tree", "C:\\work\\tree"],
      ["C:\\work\\tree\\link", "C:\\Windows"],
    ]);
    expect(DockerPolicy.recheckBinds(sources, windows({ resolvedPaths }))).toEqual([
      "C:\\work\\tree\\link",
      pipe,
    ]);
  });

  it("asks about a port Windows containers would open to every address", () => {
    const ports = create({ PortBindings: { "80/tcp": [{ HostIp: "", HostPort: "80" }] } });
    expect(DockerPolicy.evaluateContainerCreate(ports, windows()).kind).toBe("allow");
    expect(
      DockerPolicy.evaluateContainerCreate(ports, windows({ windowsContainers: true })),
    ).toMatchObject({
      kind: "ask",
      findings: [{ rule: "publishedPorts", value: "every address (80/tcp)" }],
    });
  });

  it("takes no whole drive or home for a root", () => {
    const homes = new Set(["C:\\Users\\me"]);
    for (const root of ["C:\\", "D:\\", "c:\\users\\ME"]) {
      expect(DockerPolicy.isBroadRoot(root, homes)).toBe(true);
    }
    expect(DockerPolicy.isBroadRoot("C:\\Users\\me\\app", homes)).toBe(false);
  });
});

describe("DockerPolicy.dockerApprovalAsks", () => {
  const asking = context({ rules: decodePolicy({}).rules });
  it.each([
    [
      "a folder",
      { Binds: ["/home/me/data:/data"] },
      { rule: "bindMounts", value: "/home/me/data" },
    ],
    // Written one way, resolved another: Always allows the resolved folder, so both are shown.
    [
      "a folder through a symlink",
      { Binds: ["/work/tree/link:/x"] },
      { rule: "bindMounts", value: "/work/tree/link", resolved: "/etc" },
    ],
    [
      "capabilities",
      { CapAdd: ["NET_ADMIN", "SYS_TIME"] },
      { rule: "capabilities", value: "NET_ADMIN, SYS_TIME" },
    ],
    [
      "addresses",
      { PortBindings: { "80/tcp": [{ HostIp: "0.0.0.0" }] } },
      { rule: "publishedPorts", value: "0.0.0.0 (80/tcp)" },
    ],
    [
      "namespaces",
      { PidMode: "host", IpcMode: "host" },
      { rule: "hostNamespaces", value: "pid, ipc" },
    ],
    [
      "a rule that names nothing",
      { Privileged: true },
      { rule: "privileged", value: "run it privileged" },
    ],
  ] as const)("%s", (_name, host, ask) => {
    const verdict = DockerPolicy.evaluateContainerCreate(create(host), asking);
    expect(verdict.kind).toBe("ask");
    if (verdict.kind !== "ask") return;
    expect(DockerPolicy.dockerApprovalAsks(verdict.findings)).toEqual([ask]);
  });

  it("names each compose stack an access answer shares, with its members", () => {
    expect(
      DockerPolicy.dockerStackAsks([{ name: "shop", members: ["shop-db-1", "shop_data"] }]),
    ).toEqual([{ rule: "stack", value: "shop", members: ["shop-db-1", "shop_data"] }]);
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

describe("DockerPolicy.dockerAsksIn", () => {
  it.each([
    ["approval-required", undefined, true],
    ["auto-accept-edits", undefined, true],
    ["auto", undefined, true],
    ["full-access", undefined, false],
    // A managed ceiling below Full access runs the thread asking, so Docker asks too.
    ["full-access", "auto", true],
    [undefined, undefined, true],
  ] as const)("%s under %s asks: %s", (mode, ceiling, asks) => {
    expect(DockerPolicy.dockerAsksIn(mode, ceiling)).toBe(asks);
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

  it("counts masked paths only when emptied, since Docker fills in its defaults", () => {
    const masked = (paths: ReadonlyArray<string>) =>
      DockerPolicy.dockerContainerBreaks(
        { HostConfig: { MaskedPaths: paths, ReadonlyPaths: paths } },
        context(),
      );
    expect(masked(["/proc/kcore"])).toEqual([]);
    expect(masked([])).toEqual(["run it with systempaths=unconfined"]);
  });
});

describe("DockerPolicy.dockerCreateFacts", () => {
  it("names linked containers, and networks by every name but a built-in one, default included", () => {
    const facts = DockerPolicy.dockerCreateFacts({
      HostConfig: { NetworkMode: "private", Links: ["/db:/app/db", "cache:c"] },
      NetworkingConfig: {
        EndpointsConfig: { default: {}, shareable: {}, bridge: {}, host: {}, none: {} },
      },
    });
    expect(facts.containers).toEqual(["db", "cache"]);
    expect(facts.networks).toEqual(["private", "shareable"]);
  });

  it("asks for the host's network named by its ID once the proxy spells it by name", () => {
    const hostId = "f00d".padEnd(64, "0");
    const body = {
      Image: "alpine",
      HostConfig: { NetworkMode: hostId },
      NetworkingConfig: { EndpointsConfig: { [hostId]: {} } },
    };
    expect(DockerPolicy.dockerNetworkRefs(body)).toEqual([hostId]);
    const named = DockerPolicy.dockerNetworksByName(body, new Map([[hostId, "host"]]));
    expect(DockerPolicy.dockerCreateFacts(named).networks).toEqual([]);
    expect(DockerPolicy.evaluateContainerCreate(named, context())).toMatchObject({
      kind: "ask",
      findings: [{ rule: "hostNamespaces" }],
    });
  });

  it.each([
    ["", null],
    ["default", null],
    ["host", null],
    ["private", { kind: "network", ref: "private" }],
    ["container:db", { kind: "container", ref: "db" }],
  ] as const)("network mode %j joins %j", (mode, expected) => {
    expect(DockerPolicy.dockerNetworkModeTarget(mode)).toEqual(expected);
  });
});

describe("DockerPolicy.dockerMiscasedKey", () => {
  const keys = DockerPolicy.DOCKER_BODY_KEYS.containerCreate;

  it.each([
    [{ hostconfig: { Privileged: true } }, "hostconfig"],
    [{ HostConfig: { privileged: true } }, "HostConfig.privileged"],
    [{ HostConfig: { Privileged: false, PRIVILEGED: true } }, "HostConfig.PRIVILEGED"],
    // Go folds ſ to s and the Kelvin sign to k.
    [{ HostConfig: { "Bind\u017f": ["/etc:/x"] } }, "HostConfig.Bind\u017f"],
    [{ HostConfig: { "Lin\u212As": ["db"] } }, "HostConfig.Lin\u212As"],
    [{ HostConfig: { Mounts: [{ Type: "bind", source: "/etc" }] } }, "HostConfig.Mounts.source"],
    [
      { HostConfig: { PortBindings: { "80/tcp": [{ hostIp: "0.0.0.0" }] } } },
      "HostConfig.PortBindings.80/tcp.hostIp",
    ],
  ])("refuses %j at %s", (body, path) => {
    expect(DockerPolicy.dockerMiscasedKey(body, keys)).toBe(path);
  });

  it("leaves Docker's spelling, fields it doesn't read and map keys alone", () => {
    const body = {
      Image: "alpine",
      env: ["A=1"],
      Labels: { image: "x", hostconfig: "y" },
      HostConfig: { Privileged: false, Sysctls: { privileged: "1" }, Mounts: [{ Type: "bind" }] },
    };
    expect(DockerPolicy.dockerMiscasedKey(body, keys)).toBeNull();
  });
});
