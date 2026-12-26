import {
  isRuntimeModeAbove,
  type DockerApprovalAsk,
  type DockerPolicy,
  type DockerPolicyRule,
  type DockerPolicyRules,
  type DockerRuleMode,
  type ProjectId,
  type RuntimeMode,
} from "@noli/contracts";

import {
  isWindowsDriveRoot,
  isWindowsPipe,
  sameWindowsPath,
  windowsBind,
  windowsSource,
} from "./DockerWindowsPaths.ts";

/**
 * Pure evaluation of what a create, exec, build or volume create asks for against the machine's
 * and the project's rules. Paths arrive already resolved; the proxy does the filesystem work.
 */

/** One thing a request asks for beyond an ordinary container, and how the rules answer it. */
interface DockerPolicyFinding {
  /**
   * Not rules, always refused: `engineSocket`, a bind of an engine's socket; `entitlement`, a
   * BuildKit entitlement no rule covers; `unchecked`, a mount Noli can't tell the target of.
   */
  readonly rule: DockerPolicyRule | "engineSocket" | "entitlement" | "unchecked";
  readonly mode: DockerRuleMode;
  readonly detail: string;
  /** What it names, when it names something: a folder, capabilities, addresses. */
  readonly value?: string;
  /** A folder whose path resolves elsewhere: where it resolves. */
  readonly resolved?: string;
}

export type DockerPolicyVerdict =
  | {
      readonly kind: "allow";
      /** The directories the request's bind mounts were allowed under. */
      readonly bindRoots: ReadonlyArray<string>;
    }
  | {
      readonly kind: "ask";
      readonly findings: ReadonlyArray<DockerPolicyFinding>;
      /** What an approval of every finding would let its bind mounts come from. */
      readonly bindRoots: ReadonlyArray<string>;
      /** Resolved bind sources outside the allowed roots, which Always for this project allows. */
      readonly askedBinds: ReadonlyArray<string>;
    }
  | { readonly kind: "refuse"; readonly findings: ReadonlyArray<DockerPolicyFinding> };

export interface DockerPolicyContext {
  readonly rules: DockerPolicyRules;
  /** Resolved: the thread's and its project's worktrees, the project root and its allowed bind roots. */
  readonly allowedRoots: ReadonlyArray<string>;
  /** The thread's own proxy socket, which Testcontainers mounts into Ryuk. */
  readonly ownSocketPath: string;
  /** Every engine socket, as written and resolved; on a Windows host, the folders they are in. */
  readonly engineSockets: ReadonlySet<string>;
  /**
   * Each bind source as written, resolved through symlinks (the nearest existing parent). On a
   * Windows host one that is missing here couldn't be resolved, and is refused.
   */
  readonly resolvedPaths: ReadonlyMap<string, string>;
  /** Some interface has an address other hosts can reach. */
  readonly reachable: boolean;
  /** Bind sources are Windows paths, read by `DockerWindowsPaths`. */
  readonly windowsHost?: boolean;
  /** The engine runs Windows containers, whose published ports can't be bound to loopback. */
  readonly windowsContainers?: boolean;
}

/**
 * Whether Docker asks the person in a thread in this runtime mode (under the managed ceiling, if
 * any). Only Full access runs every shell command unasked, so only there does an Ask rule, access
 * to yours or removing your volume go ahead without a question; a Refuse still refuses.
 */
export function dockerAsksIn(mode: RuntimeMode | undefined, ceiling?: RuntimeMode): boolean {
  if (mode === undefined) return true;
  return (isRuntimeModeAbove(mode, ceiling) ? ceiling : mode) !== "full-access";
}

/** The machine's rules with the project's on top; a project's Refuse also drops its bind roots. */
export function resolveDockerPolicy(
  policy: DockerPolicy,
  projectId: ProjectId,
): {
  readonly rules: DockerPolicyRules;
  readonly allowedBindRoots: ReadonlyArray<string>;
  readonly agentProjectScope: boolean;
} {
  const project = policy.projects[projectId];
  const rules = { ...policy.rules, ...project?.rules };
  return {
    rules,
    allowedBindRoots: rules.bindMounts === "refuse" ? [] : (project?.allowedBindRoots ?? []),
    agentProjectScope: project?.agentProjectScope ?? false,
  };
}

/**
 * Engine sockets that are never a bind source: they hand the container the whole engine (or, for
 * containerd, everything under it). Mac paths cover Docker Desktop and OrbStack; the SSH agent
 * socket is the Mac's own.
 */
/** Engine VMs link `/var/run` to `/run`, and a Mac resolves `/var/run` to `/private/var/run`. */
export const canonicalRunPath = (path: string) =>
  path.startsWith("/private/var/run/")
    ? `/run/${path.slice("/private/var/run/".length)}`
    : path.startsWith("/var/run/")
      ? `/run/${path.slice("/var/run/".length)}`
      : path;

export const isEngineSocket = (sockets: ReadonlySet<string>, ...paths: ReadonlyArray<string>) =>
  paths.some((path) => sockets.has(path) || sockets.has(canonicalRunPath(path)));

export function dockerEngineSocketPaths(input: {
  readonly home: string;
  readonly endpointSocket: string | null;
  readonly discovered: ReadonlyArray<string>;
}): ReadonlyArray<string> {
  return [
    ...(input.endpointSocket === null ? [] : [input.endpointSocket]),
    ...input.discovered,
    "/var/run/docker.sock",
    "/run/docker.sock",
    "/run/docker.sock.real",
    "/run/docker.raw.sock",
    "/run/containerd/containerd.sock",
    "/var/run/containerd/containerd.sock",
    "/run/host-services/ssh-auth.sock",
    `${input.home}/.docker/run/docker.sock`,
    `${input.home}/.docker/run/docker-cli-api.sock`,
    `${input.home}/.docker/run/docker-proxy.sock`,
    `${input.home}/.orbstack/run/docker.sock`,
    `${input.home}/.colima/default/docker.sock`,
    `${input.home}/.colima/docker.sock`,
  ];
}

type Json = Record<string, unknown>;
const record = (value: unknown): Json =>
  typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Json) : {};
const text = (value: unknown): string => (typeof value === "string" ? value : "");
const strings = (value: unknown): ReadonlyArray<string> =>
  Array.isArray(value) ? value.filter((item) => typeof item === "string") : [];

/** Both resolved. Only a Windows root starts with a drive letter. */
export const isWithin = (root: string, path: string) => {
  const separator = /^[A-Za-z]:/.test(root) ? "\\" : "/";
  const base = root.endsWith(separator) ? root.slice(0, -1) : root;
  return path === base || path.startsWith(`${base}${separator}`);
};

/** A resolved root that would allow every bind, or every bind from the user's home. */
export const isBroadRoot = (resolved: string, homes: ReadonlySet<string>) =>
  resolved === "/" ||
  homes.has(resolved) ||
  isWindowsDriveRoot(resolved) ||
  (/^[A-Za-z]:/.test(resolved) && [...homes].some((home) => sameWindowsPath(home, resolved)));

/** The networks every engine has, which belong to no one; a client may name them by ID too. */
export const DOCKER_BUILT_IN_NETWORKS: ReadonlySet<string> = new Set(["bridge", "none", "host"]);

/** One of those, or the `nat` network an engine for Windows containers has in their place. */
export const isBuiltInNetwork = (name: string, driver: string) =>
  DOCKER_BUILT_IN_NETWORKS.has(name) || (name === "nat" && driver === "nat");

/**
 * `NetworkMode` values and `EndpointsConfig` keys that name no network. A plain `docker run` keys
 * its endpoint `default`, a name Docker reserves.
 */
const BUILT_IN_NETWORK_MODES = new Set(["", "default", ...DOCKER_BUILT_IN_NETWORKS]);
const BUILT_IN_ENDPOINTS = new Set(["default", ...DOCKER_BUILT_IN_NETWORKS]);

/**
 * The networks a create joins, by name or ID, that are built in. Docker turns a built-in
 * network's ID into its mode (`host` by ID shares the host's network), so the rules must see it.
 */
export function dockerNetworkRefs(body: unknown): ReadonlyArray<string> {
  const json = record(body);
  const mode = dockerNetworkModeTarget(text(record(json.HostConfig).NetworkMode));
  return [
    ...new Set([
      ...(mode?.kind === "network" ? [mode.ref] : []),
      ...Object.keys(record(record(json.NetworkingConfig).EndpointsConfig)).filter(
        (name) => !BUILT_IN_ENDPOINTS.has(name),
      ),
    ]),
  ];
}

/** The create with each network reference in `names` (an ID of a built-in) spelled by its name. */
export function dockerNetworksByName(body: unknown, names: ReadonlyMap<string, string>): unknown {
  if (names.size === 0) return body;
  const json = record(body);
  const host = record(json.HostConfig);
  const networking = record(json.NetworkingConfig);
  const mode = text(host.NetworkMode);
  const endpoints = networking.EndpointsConfig;
  return {
    ...json,
    ...(json.HostConfig === undefined
      ? {}
      : { HostConfig: { ...host, NetworkMode: names.get(mode) ?? host.NetworkMode } }),
    ...(endpoints === undefined
      ? {}
      : {
          NetworkingConfig: {
            ...networking,
            EndpointsConfig: Object.fromEntries(
              Object.entries(record(endpoints)).map(([key, value]) => [
                names.get(key) ?? key,
                value,
              ]),
            ),
          },
        }),
  };
}

/**
 * Where a body names fields the proxy reads, by Docker's spelling: a nested shape is a struct,
 * `"*"` a map whose values all have that shape, null a value read whole.
 */
export interface DockerKeyShape {
  readonly [key: string]: DockerKeyShape | null;
}

const MOUNT_KEYS: DockerKeyShape = {
  Type: null,
  Source: null,
  VolumeOptions: { DriverConfig: { Name: null, Options: null } },
};

export const DOCKER_BODY_KEYS = {
  containerCreate: {
    Image: null,
    Labels: null,
    HostConfig: {
      Privileged: null,
      CapAdd: null,
      SecurityOpt: null,
      MaskedPaths: null,
      ReadonlyPaths: null,
      Devices: null,
      DeviceCgroupRules: null,
      DeviceRequests: null,
      Sysctls: null,
      NetworkMode: null,
      PidMode: null,
      IpcMode: null,
      UsernsMode: null,
      UTSMode: null,
      CgroupnsMode: null,
      Binds: null,
      Mounts: MOUNT_KEYS,
      VolumesFrom: null,
      Links: null,
      RestartPolicy: { Name: null },
      VolumeDriver: null,
      PublishAllPorts: null,
      PortBindings: { "*": { HostIp: null, HostPort: null } },
    },
    NetworkingConfig: { EndpointsConfig: null },
  },
  execCreate: { Privileged: null },
  networkCreate: { Labels: null },
  networkConnect: { Container: null },
  volumeCreate: { Name: null, Driver: null, DriverOpts: null, Labels: null },
} satisfies Record<string, DockerKeyShape>;

/** Go's case folding as `encoding/json` matches field names: ASCII case, plus ſ for s and K for k. */
const foldKey = (key: string) => key.toLowerCase().replaceAll("\u017f", "s");

/**
 * A key the proxy reads, spelled in another case: Docker's decoder matches field names without
 * case, so `hostconfig` would pass the checks unseen and still be applied. Its path, or null.
 */
export function dockerMiscasedKey(body: unknown, shape: DockerKeyShape, at = ""): string | null {
  if (Array.isArray(body)) {
    for (const item of body) {
      const found = dockerMiscasedKey(item, shape, at);
      if (found !== null) return found;
    }
    return null;
  }
  if (typeof body !== "object" || body === null) return null;
  const values = shape["*"];
  if (values !== undefined) {
    for (const [key, value] of Object.entries(body)) {
      const found = values === null ? null : dockerMiscasedKey(value, values, `${at}${key}.`);
      if (found !== null) return found;
    }
    return null;
  }
  const known = new Map(Object.keys(shape).map((key) => [foldKey(key), key] as const));
  for (const [key, value] of Object.entries(body)) {
    const canonical = known.get(foldKey(key));
    if (canonical === undefined) continue;
    if (key !== canonical) return `${at}${key}`;
    const inner = shape[canonical];
    const found = inner == null ? null : dockerMiscasedKey(value, inner, `${at}${key}.`);
    if (found !== null) return found;
  }
  return null;
}

/** What a container create names, read from its JSON body (never from a query copy of it). */
interface DockerCreateFacts {
  /** Host paths mounted with `Binds` or a `bind` mount. */
  readonly binds: ReadonlyArray<string>;
  /** Named volumes it mounts; created implicitly by Docker when missing. */
  readonly volumes: ReadonlyArray<string>;
  /** Networks it joins by name or ID, besides the built-in modes. */
  readonly networks: ReadonlyArray<string>;
  /** Containers whose namespaces, volumes or environment it shares (`container:<ref>`, `VolumesFrom`, `Links`). */
  readonly containers: ReadonlyArray<string>;
  /** Docker restarts it on its own (a restart policy other than `no`). */
  readonly restarts: boolean;
}

const NAMESPACE_FIELDS = [
  "NetworkMode",
  "PidMode",
  "IpcMode",
  "UsernsMode",
  "UTSMode",
  "CgroupnsMode",
] as const;

/** What a `NetworkMode` (a create's, or a classic build's `networkmode`) joins: null for a built-in mode. */
export function dockerNetworkModeTarget(
  mode: string,
): { readonly kind: "container" | "network"; readonly ref: string } | null {
  if (mode.startsWith("container:"))
    return { kind: "container", ref: mode.slice("container:".length) };
  return BUILT_IN_NETWORK_MODES.has(mode) ? null : { kind: "network", ref: mode };
}

/**
 * On a Windows host an entry that can't be read one way only is a bind source as a whole, which
 * the rules then refuse, as is a mount type they don't know.
 */
function windowsMounts(host: Json): Pick<DockerCreateFacts, "binds" | "volumes"> {
  const binds: Array<string> = [];
  const volumes: Array<string> = [];
  for (const spec of strings(host.Binds)) {
    // A target alone, an anonymous volume.
    if (/^\/[^:]*$/.test(spec)) continue;
    const bind = windowsBind(spec);
    if (bind === null) binds.push(spec);
    else (bind.volume ? volumes : binds).push(bind.source);
  }
  for (const mount of Array.isArray(host.Mounts) ? host.Mounts.map(record) : []) {
    const source = text(mount.Source);
    if (mount.Type === "volume") {
      if (source !== "") volumes.push(source);
    } else if (mount.Type !== "tmpfs" && mount.Type !== "image") binds.push(source);
  }
  return { binds: [...new Set(binds)], volumes: [...new Set(volumes)] };
}

export function dockerCreateFacts(body: unknown, windowsHost = false): DockerCreateFacts {
  const json = record(body);
  const host = record(json.HostConfig);
  const binds: Array<string> = [];
  const volumes: Array<string> = [];
  for (const bind of strings(host.Binds)) {
    const [source = "", ...rest] = bind.split(":");
    if (rest.length === 0) continue;
    if (source.startsWith("/")) binds.push(source);
    else if (source !== "") volumes.push(source);
  }
  for (const mount of Array.isArray(host.Mounts) ? host.Mounts.map(record) : []) {
    const source = text(mount.Source);
    if (mount.Type === "bind" && source !== "") binds.push(source);
    if (mount.Type === "volume" && source !== "") volumes.push(source);
  }
  const networks = new Set<string>();
  const mode = dockerNetworkModeTarget(text(host.NetworkMode));
  if (mode?.kind === "network") networks.add(mode.ref);
  for (const name of Object.keys(record(record(json.NetworkingConfig).EndpointsConfig))) {
    if (!BUILT_IN_ENDPOINTS.has(name)) networks.add(name);
  }
  const containers = new Set<string>();
  for (const field of NAMESPACE_FIELDS) {
    const value = text(host[field]);
    if (value.startsWith("container:")) containers.add(value.slice("container:".length));
  }
  for (const from of strings(host.VolumesFrom)) {
    const ref = from.split(":")[0] ?? "";
    if (ref !== "") containers.add(ref);
  }
  // `<name>[:<alias>]`; a linked container's environment is copied into this one.
  for (const link of strings(host.Links)) {
    const ref = (link.split(":")[0] ?? "").replace(/^\//, "");
    if (ref !== "") containers.add(ref);
  }
  const restart = text(record(host.RestartPolicy).Name);
  return {
    ...(windowsHost
      ? windowsMounts(host)
      : { binds: [...new Set(binds)], volumes: [...new Set(volumes)] }),
    networks: [...networks],
    containers: [...containers],
    restarts: restart !== "" && restart !== "no",
  };
}

/**
 * The volume Docker would make for a named volume a create mounts, with the driver, options and
 * labels the mount asks for (the rules have already seen them): Docker would apply them.
 */
export function dockerImplicitVolume(body: unknown, name: string) {
  const host = record(record(body).HostConfig);
  const mount = (Array.isArray(host.Mounts) ? host.Mounts.map(record) : []).find(
    (each) => each.Type === "volume" && text(each.Source) === name,
  );
  if (mount !== undefined) {
    const options = record(mount.VolumeOptions);
    const driver = record(options.DriverConfig);
    return {
      Name: name,
      ...(text(driver.Name) === "" ? {} : { Driver: text(driver.Name) }),
      ...(driver.Options === undefined ? {} : { DriverOpts: record(driver.Options) }),
      ...(options.Labels === undefined ? {} : { Labels: record(options.Labels) }),
    };
  }
  const driver = text(host.VolumeDriver);
  return { Name: name, ...(driver === "" ? {} : { Driver: driver }) };
}

/**
 * Security options that keep the default confinement or add to it; any other loosens it: a
 * custom seccomp or AppArmor profile, `label=type:spc_t`, `label=disable` (or a bare `disable`).
 * Docker splits an option at its first `=`, or at its first `:` when it has no `=`.
 */
function loosensConfinement(option: string): boolean {
  if (option === "no-new-privileges") return false;
  const at = option.includes("=") ? option.indexOf("=") : option.indexOf(":");
  if (at < 0) return true;
  const key = option.slice(0, at);
  const value = option.slice(at + 1);
  switch (key) {
    case "no-new-privileges":
      return false;
    case "seccomp":
      return value !== "builtin";
    case "apparmor":
      return value !== "docker-default";
    case "label":
      return !/^(?:user|role|level):/.test(value);
    default:
      return true;
  }
}

/** A custom seccomp profile arrives as its whole JSON; the question names it shortly. */
const securityOptionText = (option: string) =>
  /^seccomp[=:]\s*\{/.test(option) ? "a custom seccomp profile" : option;

const isLoopback = (address: string) =>
  address === "::1" || address === "localhost" || /^127\./.test(address);

function finding(
  rules: DockerPolicyRules,
  rule: DockerPolicyRule,
  detail: string,
  value?: string,
): DockerPolicyFinding {
  return { rule, mode: rules[rule], detail, ...(value === undefined ? {} : { value }) };
}

function verdictOf(
  findings: ReadonlyArray<DockerPolicyFinding>,
  bindRoots: ReadonlyArray<string>,
  askedBinds: ReadonlyArray<string> = [],
): DockerPolicyVerdict {
  const blocking = findings.filter((item) => item.mode !== "allow");
  if (blocking.some((item) => item.mode === "refuse")) {
    return { kind: "refuse", findings: blocking.filter((item) => item.mode === "refuse") };
  }
  if (blocking.length > 0) {
    return {
      kind: "ask",
      findings: blocking,
      bindRoots: [...new Set([...bindRoots, ...askedBinds])],
      askedBinds: [...new Set(askedBinds)],
    };
  }
  return { kind: "allow", bindRoots: [...new Set(bindRoots)] };
}

type BindTarget =
  /** The engine itself: never a bind source. */
  | { readonly kind: "engine"; readonly resolved: string }
  | { readonly kind: "path"; readonly resolved: string }
  | { readonly kind: "unchecked"; readonly reason: string };

/** Where a bind source leads. */
function bindTarget(
  source: string,
  context: Pick<
    DockerPolicyContext,
    "engineSockets" | "resolvedPaths" | "ownSocketPath" | "windowsHost"
  >,
): BindTarget {
  if (context.windowsHost !== true) {
    const resolved = context.resolvedPaths.get(source) ?? source;
    return {
      kind: isEngineSocket(context.engineSockets, source, resolved) ? "engine" : "path",
      resolved,
    };
  }
  const named = windowsSource(source);
  if (named.kind === "engine") return { kind: "engine", resolved: source };
  if (named.kind === "unchecked") return named;
  const resolved = context.resolvedPaths.get(source);
  if (resolved === undefined) {
    return {
      kind: "unchecked",
      reason: "it leads somewhere Noli can't follow, or its drive is mapped for this user alone",
    };
  }
  return {
    kind: [...context.engineSockets].some((folder) => isWithin(folder, resolved))
      ? "engine"
      : "path",
    resolved,
  };
}

/** Checks bind sources: engine sockets never, the thread's socket always, else the roots. */
function bindFindings(
  sources: ReadonlyArray<string>,
  context: DockerPolicyContext,
): {
  readonly findings: ReadonlyArray<DockerPolicyFinding>;
  readonly roots: ReadonlyArray<string>;
  readonly asked: ReadonlyArray<string>;
} {
  const findings: Array<DockerPolicyFinding> = [];
  const roots: Array<string> = [];
  const asked: Array<string> = [];
  for (const source of sources) {
    const lead = bindTarget(source, context);
    if (lead.kind === "unchecked") {
      findings.push({
        rule: "unchecked",
        mode: "refuse",
        detail: `mount ${source || "something with no source"}, which Noli can't check: ${lead.reason}`,
      });
      continue;
    }
    const { resolved } = lead;
    if (lead.kind === "engine") {
      findings.push({
        rule: "engineSocket",
        mode: "refuse",
        detail:
          context.windowsHost === true && isWindowsPipe(source)
            ? `mount the named pipe ${source}, which can hand over the Docker engine`
            : `mount the Docker engine's socket ${source}`,
      });
      continue;
    }
    if (source === context.ownSocketPath || resolved === context.ownSocketPath) continue;
    const root = context.allowedRoots.find((candidate) => isWithin(candidate, resolved));
    if (root !== undefined) {
      roots.push(root);
      continue;
    }
    const item = {
      ...finding(context.rules, "bindMounts", `mount ${source} from outside the project`, source),
      ...(resolved === source ? {} : { resolved }),
    };
    findings.push(item);
    if (item.mode === "allow") roots.push(resolved);
    else asked.push(resolved);
  }
  return { findings, roots, asked };
}

/** An approval's `asks`: each finding a rule asks about, by what it names. */
export function dockerApprovalAsks(
  findings: ReadonlyArray<DockerPolicyFinding>,
): ReadonlyArray<DockerApprovalAsk> {
  return findings.flatMap(({ rule, value, detail, resolved }) =>
    rule === "engineSocket" || rule === "entitlement" || rule === "unchecked"
      ? []
      : [{ rule, value: value ?? detail, ...(resolved === undefined ? {} : { resolved }) }],
  );
}

/** An access question's `asks`: each compose stack the answer shares, with its members. */
export function dockerStackAsks(
  stacks: ReadonlyArray<{ readonly name: string; readonly members: ReadonlyArray<string> }>,
): ReadonlyArray<DockerApprovalAsk> {
  return stacks.map(({ name, members }) => ({ rule: "stack", value: name, members }));
}

/** The checks a container create's body needs, in the order they are worded. */
export function evaluateContainerCreate(
  body: unknown,
  context: DockerPolicyContext,
): DockerPolicyVerdict {
  const { findings, binds } = containerFindings(body, context);
  return verdictOf(findings, binds.roots, binds.asked);
}

/**
 * What an existing container's config breaks under policy: it never passed the proxy, so Adopt
 * and a question about access list these first.
 */
export function dockerContainerBreaks(
  inspect: unknown,
  context: DockerPolicyContext,
): ReadonlyArray<string> {
  const host = record(record(inspect).HostConfig);
  // Docker fills in its default masked paths at create; only emptied lists are unconfined.
  const emptied = (paths: unknown) => (Array.isArray(paths) && paths.length === 0 ? [] : null);
  return containerFindings(
    {
      HostConfig: {
        ...host,
        MaskedPaths: emptied(host.MaskedPaths),
        ReadonlyPaths: emptied(host.ReadonlyPaths),
      },
    },
    context,
  )
    .findings.filter((item) => item.mode !== "allow")
    .map((item) => item.detail);
}

/** What an existing volume's driver or options break under policy. */
export function dockerVolumeBreaks(
  inspect: unknown,
  rules: DockerPolicyRules,
): ReadonlyArray<string> {
  const json = record(inspect);
  const verdict = evaluateVolumeCreate({ Driver: json.Driver, DriverOpts: json.Options }, rules);
  return verdict.kind === "allow" ? [] : verdict.findings.map((item) => item.detail);
}

function containerFindings(body: unknown, context: DockerPolicyContext) {
  const json = record(body);
  const host = record(json.HostConfig);
  const { rules } = context;
  const findings: Array<DockerPolicyFinding> = [];
  if (host.Privileged === true) findings.push(finding(rules, "privileged", "run it privileged"));
  const capabilities = strings(host.CapAdd);
  if (capabilities.length > 0) {
    findings.push(
      finding(
        rules,
        "capabilities",
        `add the capabilities ${capabilities.join(", ")}`,
        capabilities.join(", "),
      ),
    );
  }
  const unconfined = strings(host.SecurityOpt).filter(loosensConfinement).map(securityOptionText);
  // The CLI sends `systempaths=unconfined` as empty lists; any list replaces Docker's masking.
  if (Array.isArray(host.MaskedPaths) || Array.isArray(host.ReadonlyPaths)) {
    unconfined.push("systempaths=unconfined");
  }
  if (unconfined.length > 0) {
    findings.push(
      finding(
        rules,
        "securityOptions",
        `run it with ${unconfined.join(", ")}`,
        unconfined.join(", "),
      ),
    );
  }
  if (
    (Array.isArray(host.Devices) && host.Devices.length > 0) ||
    strings(host.DeviceCgroupRules).length > 0
  ) {
    findings.push(finding(rules, "devices", "give it host devices"));
  }
  if (Array.isArray(host.DeviceRequests) && host.DeviceRequests.length > 0) {
    findings.push(finding(rules, "gpus", "give it GPUs"));
  }
  if (Object.keys(record(host.Sysctls)).length > 0) {
    findings.push(finding(rules, "sysctls", "set kernel parameters (sysctls)"));
  }
  const shared = NAMESPACE_FIELDS.filter((field) => host[field] === "host");
  if (shared.length > 0) {
    const names = shared.map((field) => field.replace(/Mode$/, "").toLowerCase()).join(", ");
    findings.push(finding(rules, "hostNamespaces", `share the host's ${names} namespace`, names));
  }
  const facts = dockerCreateFacts(json, context.windowsHost);
  const binds = bindFindings(facts.binds, context);
  findings.push(...binds.findings);
  const volumeDriver = text(host.VolumeDriver);
  const mountDrivers = (Array.isArray(host.Mounts) ? host.Mounts.map(record) : [])
    .filter((mount) => mount.Type === "volume")
    .map((mount) => record(record(mount.VolumeOptions).DriverConfig))
    .filter(
      (config) =>
        (text(config.Name) !== "" && text(config.Name) !== "local") ||
        Object.keys(record(config.Options)).length > 0,
    );
  if ((volumeDriver !== "" && volumeDriver !== "local") || mountDrivers.length > 0) {
    findings.push(
      finding(
        rules,
        "volumeDrivers",
        "use a volume driver or driver options that can reach the host",
      ),
    );
  }
  if (context.reachable) {
    if (host.PublishAllPorts === true) {
      findings.push(finding(rules, "publishedPorts", "publish every port on every address"));
    }
    // With no address Noli binds the port to loopback, which Windows containers can't do.
    const everywhere = context.windowsContainers === true ? "every address" : "";
    const open = Object.entries(record(host.PortBindings)).flatMap(([port, bindings]) =>
      (Array.isArray(bindings) ? bindings.map(record) : [])
        .map((binding) => text(binding.HostIp) || everywhere)
        .filter((address) => address !== "" && !isLoopback(address))
        .map((address) => `${address} (${port})`),
    );
    if (open.length > 0) {
      findings.push(
        finding(rules, "publishedPorts", `publish ports on ${open.join(", ")}`, open.join(", ")),
      );
    }
  }
  return { findings, binds };
}

/** `exec` can raise privileges in a running container; nothing else in its body is a rule. */
export function evaluateExecCreate(body: unknown, rules: DockerPolicyRules): DockerPolicyVerdict {
  return verdictOf(
    record(body).Privileged === true
      ? [finding(rules, "privileged", "run a command privileged")]
      : [],
    [],
  );
}

/** The classic builder's only reach beyond its container is the host network. */
export function evaluateBuild(
  query: URLSearchParams,
  rules: DockerPolicyRules,
): DockerPolicyVerdict {
  return verdictOf(
    query.get("networkmode") === "host"
      ? [finding(rules, "hostNamespaces", "build with the host's network")]
      : [],
    [],
  );
}

/**
 * A BuildKit `Solve`'s entitlements; BuildKit enforces them on every step under it, so they are
 * all a build can reach beyond its own containers.
 */
export function evaluateSolveEntitlements(
  entitlements: ReadonlyArray<string>,
  rules: DockerPolicyRules,
): DockerPolicyVerdict {
  const findings = [...new Set(entitlements)].map((entitlement): DockerPolicyFinding => {
    if (entitlement === "network.host") {
      return finding(rules, "hostNamespaces", "build with the host's network (network.host)");
    }
    if (entitlement === "security.insecure") {
      return finding(rules, "privileged", "run build steps privileged (security.insecure)");
    }
    if (entitlement === "device" || entitlement.startsWith("device=")) {
      return finding(rules, "devices", `give build steps host devices (${entitlement})`);
    }
    return { rule: "entitlement", mode: "refuse", detail: `use the ${entitlement} entitlement` };
  });
  return verdictOf(findings, []);
}

/** The `local` driver's options can bind any host path, so options ask too. */
export function evaluateVolumeCreate(body: unknown, rules: DockerPolicyRules): DockerPolicyVerdict {
  const json = record(body);
  const driver = text(json.Driver);
  return verdictOf(
    (driver !== "" && driver !== "local") || Object.keys(record(json.DriverOpts)).length > 0
      ? [finding(rules, "volumeDrivers", "create a volume with a driver or driver options")]
      : [],
    [],
  );
}

/** The bind sources a created container's config names, for the recheck on every start. */
export function dockerContainerBindSources(
  inspect: unknown,
  windowsHost = false,
): ReadonlyArray<string> {
  const host = record(record(inspect).HostConfig);
  return dockerCreateFacts({ HostConfig: { Binds: host.Binds, Mounts: host.Mounts } }, windowsHost)
    .binds;
}

/** What a start would reach outside its allowed roots now, or an empty list. */
export function recheckBinds(
  sources: ReadonlyArray<string>,
  context: Omit<DockerPolicyContext, "rules" | "reachable">,
): ReadonlyArray<string> {
  return sources.filter((source) => {
    const target = bindTarget(source, context);
    if (target.kind !== "path") return true;
    const { resolved } = target;
    if (source === context.ownSocketPath || resolved === context.ownSocketPath) return false;
    return !context.allowedRoots.some((root) => isWithin(root, resolved));
  });
}

/**
 * A port published with no host address listens on every address; it is bound to loopback
 * instead, and also to `::1` when it names a single non-zero host port and the machine has an IPv6 loopback
 * (with no host port, Docker Desktop would give the two addresses different ports).
 */
export function bindPortsToLoopback(body: unknown, ipv6Loopback: boolean): unknown {
  const json = record(body);
  const host = record(json.HostConfig);
  const bindings = record(host.PortBindings);
  if (Object.keys(bindings).length === 0) return body;
  const next: Record<string, unknown> = {};
  for (const [port, list] of Object.entries(bindings)) {
    if (!Array.isArray(list)) {
      next[port] = list;
      continue;
    }
    next[port] = list.flatMap((value) => {
      const binding = record(value);
      if (text(binding.HostIp) !== "") return [value];
      const hostPort = text(binding.HostPort);
      const fixed = /^[1-9][0-9]*$/.test(hostPort);
      return [
        { ...binding, HostIp: "127.0.0.1" },
        ...(fixed && ipv6Loopback ? [{ ...binding, HostIp: "::1" }] : []),
      ];
    });
  }
  return { ...json, HostConfig: { ...host, PortBindings: next } };
}
