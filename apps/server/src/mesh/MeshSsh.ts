// oxlint-disable effecttsgo/node-builtin-import -- a random marker id from node:crypto; Effect has no UUID helper here.
import * as NodeCrypto from "node:crypto";

import { MeshError, type MeshSshStatus } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import { resolveSelfInvocation, selfInvocationArgs } from "@noli/shared/nodeRuntime";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Semaphore from "effect/Semaphore";

import * as MeshControl from "./MeshControl.ts";
import * as MeshPaths from "./MeshPaths.ts";
import { sshProxyArgs } from "./sshProxy.ts";

/** Marks the lines this app adds to `~/.ssh/config`; found anywhere, nothing is added again. */
export const MESH_SSH_INCLUDE_MARKER = "# Noli Mesh SSH aliases (managed; paired machines only)";

const INSTANCE_ID = /^[0-9a-f]{64}$/;
const PIN_LINE = /^noli-([0-9a-f]{64}) (ssh-ed25519 [A-Za-z0-9+/]+=*)$/;
// SSH string "ssh-ed25519" then the length of exactly one 32-byte public key.
const ED25519_BLOB_PREFIX = Buffer.from("\0\0\0\x0bssh-ed25519\0\0\0\x20", "latin1");
const CONTROL_CHARACTER = /[\0-\x1f\x7f]/;
// ssh_config expands these in file paths; a path holding one is refused, not escaped.
const CONFIG_PATH_UNSAFE = /[%$~*?[\]{}"\\]/;

const isEd25519HostKey = (key: string) => {
  if (!key.startsWith("ssh-ed25519 ")) return false;
  const encoded = key.slice("ssh-ed25519 ".length);
  const blob = Buffer.from(encoded, "base64");
  return (
    blob.length === 51 &&
    blob.subarray(0, ED25519_BLOB_PREFIX.length).equals(ED25519_BLOB_PREFIX) &&
    blob.toString("base64") === encoded
  );
};

/**
 * `noli-<name>` for each paired server, from its name in lowercase letters, digits and dashes.
 * A name two servers share also carries the start of each one's instance id.
 */
export const meshSshHosts = (
  servers: ReadonlyArray<{ readonly instance_id: string; readonly name: string }>,
) => {
  const slugs = servers.map((server) => {
    const slug = server.name
      .normalize("NFKD")
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 40);
    return slug === "" ? server.instance_id.slice(0, 12) : slug;
  });
  return new Map(
    servers.map((server, index) => {
      const slug = slugs[index]!;
      const shared = slugs.indexOf(slug) !== slugs.lastIndexOf(slug);
      return [
        server.instance_id,
        `noli-${shared ? `${slug}-${server.instance_id.slice(0, 8)}` : slug}`,
      ] as const;
    }),
  );
};

// OpenSSH expands `%` tokens in ProxyCommand before the shell sees it, so a literal one doubles.
const proxyArgument = (value: string) =>
  `'${value.replaceAll("%", "%%").replaceAll("'", `'\\''`)}'`;

/** One alias. Every way to authenticate other than the helper's pinned pairing is off. */
const renderHost = (input: {
  readonly host: string;
  readonly instanceId: string;
  readonly proxyCommand: string;
  readonly knownHostsFile: string;
}) =>
  [
    `Host ${input.host}`,
    "    User noli",
    `    ProxyCommand ${input.proxyCommand}`,
    "    ProxyJump none",
    `    HostKeyAlias noli-${input.instanceId}`,
    "    HostKeyAlgorithms ssh-ed25519",
    "    StrictHostKeyChecking yes",
    `    UserKnownHostsFile "${input.knownHostsFile}"`,
    "    GlobalKnownHostsFile /dev/null",
    "    VerifyHostKeyDNS no",
    "    CheckHostIP no",
    "    UpdateHostKeys no",
    "    CanonicalizeHostname no",
    "    BatchMode yes",
    "    PreferredAuthentications none",
    "    PubkeyAuthentication no",
    "    PasswordAuthentication no",
    "    KbdInteractiveAuthentication no",
    "    GSSAPIAuthentication no",
    "    HostbasedAuthentication no",
    "    IdentityAgent none",
    "    IdentityFile none",
    "    IdentitiesOnly yes",
    "    ForwardAgent no",
    "    ForwardX11 no",
    "    PermitLocalCommand no",
    "    LocalCommand none",
    "    ControlMaster no",
    "    ControlPath none",
    "    ControlPersist no",
    "    ConnectTimeout 30",
    "",
  ].join("\n");

export class MeshSsh extends Context.Service<
  MeshSsh,
  {
    readonly status: Effect.Effect<MeshSshStatus>;
    /** Writes an alias for every paired server whose SSH host key the helper serves now. */
    readonly refresh: Effect.Effect<MeshSshStatus, MeshError>;
    /** The OpenSSH alias of one paired server, written first if needed. */
    readonly aliasFor: (instanceId: string) => Effect.Effect<string, MeshError>;
    /** Drops the aliases of servers that are no longer paired. Never fails. */
    readonly prune: Effect.Effect<void>;
  }
>()("noli/mesh/MeshSsh") {}

const make = Effect.gen(function* () {
  const control = yield* MeshControl.MeshControl;
  const paths = yield* MeshPaths.MeshPaths;
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const home = yield* HostProcess.HomeDirectory;
  const supported = (yield* HostProcess.Platform) !== "win32";
  const invocation = yield* resolveSelfInvocation();
  const lock = yield* Semaphore.make(1);

  const sshDirectory = path.join(home, ".ssh");
  const managedDirectory = path.join(sshDirectory, "noli");
  const managedConfig = path.join(managedDirectory, "config");
  const knownHostsFile = path.join(managedDirectory, "known_hosts");
  const userConfig = path.join(sshDirectory, "config");
  const includeBlock = [
    MESH_SSH_INCLUDE_MARKER,
    // Scoped to the aliases, then back to the top-level context the user's lines start in.
    "Host noli-*",
    `    Include "${managedConfig}"`,
    "Host *",
    "",
  ].join("\n");

  const rejected = (detail: string) => new MeshError({ reason: "rejected", detail });
  const storageError = (cause: { readonly message: string }) =>
    rejected(`Could not write the SSH configuration for paired machines: ${cause.message}`);

  const readText = (file: string) =>
    fs.readFileString(file).pipe(
      Effect.catchIf(
        (error) => error.reason._tag === "NotFound",
        () => Effect.succeed(""),
      ),
    );

  const replaceFile = Effect.fnUntraced(function* (file: string, content: Uint8Array) {
    const temporary = `${file}.${NodeCrypto.randomUUID()}.tmp`;
    const mode = yield* fs.stat(file).pipe(
      Effect.map((info) => info.mode & 0o777),
      Effect.orElseSucceed(() => 0o600),
    );
    yield* Effect.gen(function* () {
      yield* fs.writeFile(temporary, content, { mode });
      yield* fs.chmod(temporary, mode);
      yield* fs.rename(temporary, file);
    }).pipe(Effect.tapError(() => fs.remove(temporary).pipe(Effect.ignore)));
  });

  const readPins = readText(knownHostsFile).pipe(
    Effect.map(
      (text) =>
        new Map(
          text.split("\n").flatMap((line) => {
            const match = PIN_LINE.exec(line.trim());
            return match === null ? [] : [[match[1]!, match[2]!] as const];
          }),
        ),
    ),
  );

  const proxyArguments = [invocation.command, ...selfInvocationArgs(invocation, [])];
  const proxyCommand = (instanceId: string) =>
    [
      // Desktop builds run the CLI with the Electron binary, which needs this to act as Node.
      "/usr/bin/env",
      "ELECTRON_RUN_AS_NODE=1",
      ...[
        invocation.command,
        ...selfInvocationArgs(invocation, sshProxyArgs(paths.controlPath, instanceId)),
      ].map(proxyArgument),
    ].join(" ");
  // ssh_config reads each line raw, and expands tokens in file paths: refused, never escaped.
  const unwritable =
    [...proxyArguments, paths.controlPath, managedConfig].some((value) =>
      CONTROL_CHARACTER.test(value),
    ) || CONFIG_PATH_UNSAFE.test(managedDirectory);

  /**
   * Rewrites the managed files from the paired servers and their pins, and adds the Include to
   * `~/.ssh/config` once. A server that is no longer paired loses its alias and its pin.
   */
  const write = Effect.fnUntraced(function* (
    servers: ReadonlyArray<{ readonly instance_id: string; readonly name: string }>,
    pins: ReadonlyMap<string, string>,
  ) {
    if (unwritable) {
      return yield* rejected(
        "Noli's install or home folder path has characters an SSH configuration cannot hold.",
      );
    }
    const usable = servers
      .filter((server) => INSTANCE_ID.test(server.instance_id) && pins.has(server.instance_id))
      .toSorted((a, b) => a.instance_id.localeCompare(b.instance_id));
    const hosts = meshSshHosts(usable);
    const config = [
      "# Written by Noli: an alias for each paired machine, reached only through Noli Mesh.",
      "# Rewritten whenever pairings change; edits here are lost.",
      "",
      ...usable.map((server) =>
        renderHost({
          host: hosts.get(server.instance_id)!,
          instanceId: server.instance_id,
          proxyCommand: proxyCommand(server.instance_id),
          knownHostsFile,
        }),
      ),
    ].join("\n");
    const knownHosts = usable
      .map((server) => `noli-${server.instance_id} ${pins.get(server.instance_id)!}\n`)
      .join("");

    for (const directory of [sshDirectory, managedDirectory]) {
      if (!(yield* fs.exists(directory))) {
        yield* fs.makeDirectory(directory, { recursive: true, mode: 0o700 });
      }
    }
    const encoder = new TextEncoder();
    // No write when nothing changed.
    if ((yield* readText(knownHostsFile)) !== knownHosts) {
      yield* replaceFile(knownHostsFile, encoder.encode(knownHosts));
    }
    if ((yield* readText(managedConfig)) !== config) {
      yield* replaceFile(managedConfig, encoder.encode(config));
    }

    const existing = yield* fs.readFile(userConfig).pipe(
      Effect.catchIf(
        (error) => error.reason._tag === "NotFound",
        () => Effect.succeed(new Uint8Array()),
      ),
    );
    if (Buffer.from(existing).includes(MESH_SSH_INCLUDE_MARKER)) return hosts;
    // A linked config belongs to whoever manages it; replacing the link would cut it loose.
    const linked = yield* fs.readLink(userConfig).pipe(Effect.isSuccess);
    if (linked) {
      return yield* rejected(
        `~/.ssh/config is a link, so Noli did not change it. Add these lines at its top:\n${includeBlock}`,
      );
    }
    // First, because OpenSSH keeps the first value it reads; the user's own bytes follow as they were.
    yield* replaceFile(userConfig, Buffer.concat([encoder.encode(includeBlock), existing]));
    return hosts;
  });

  const locked = <A, E>(effect: Effect.Effect<A, E>) => lock.withPermits(1)(effect);

  const unsupported = () =>
    rejected("Mesh SSH aliases need OpenSSH on macOS or Linux; this machine runs Windows.");

  const pairedServers = control.status.pipe(
    Effect.map((status) => status.servers),
    Effect.mapError(MeshControl.toMeshError),
  );

  const status: MeshSsh["Service"]["status"] = Effect.gen(function* () {
    if (!supported) return { supported, included: false, aliases: [] };
    const included = (yield* readText(userConfig)).includes(MESH_SSH_INCLUDE_MARKER);
    const pins = yield* readPins;
    const servers = yield* pairedServers;
    const pinned = servers
      .filter((server) => pins.has(server.instance_id))
      .toSorted((a, b) => a.instance_id.localeCompare(b.instance_id));
    return {
      supported,
      included,
      aliases: [...meshSshHosts(pinned)].map(([instanceId, host]) => ({ instanceId, host })),
    };
  }).pipe(Effect.orElseSucceed(() => ({ supported, included: false, aliases: [] })));

  /** A host key for each server that serves one now; the others keep what they had. */
  const pinFresh = Effect.fnUntraced(function* (
    pins: Map<string, string>,
    instanceId: string,
    hostKey: string,
  ) {
    if (!isEd25519HostKey(hostKey)) {
      return yield* rejected("The paired machine served an SSH host key Noli cannot pin.");
    }
    const pinned = pins.get(instanceId);
    if (pinned !== undefined && pinned !== hostKey) {
      return yield* rejected(
        "The paired machine's SSH host key changed. Forget the machine and pair with it again.",
      );
    }
    pins.set(instanceId, hostKey);
  });

  const aliasFor: MeshSsh["Service"]["aliasFor"] = Effect.fn("MeshSsh.aliasFor")(
    function* (instanceId) {
      if (!supported) return yield* unsupported();
      const servers = yield* pairedServers;
      if (!servers.some((server) => server.instance_id === instanceId)) {
        return yield* rejected("This machine is not paired with that machine.");
      }
      const hostKey = yield* control
        .sshInfo(instanceId)
        .pipe(Effect.mapError(MeshControl.toMeshError));
      const hosts = yield* locked(
        Effect.gen(function* () {
          const pins = new Map(yield* readPins);
          yield* pinFresh(pins, instanceId, hostKey);
          return yield* write(servers, pins);
        }),
      ).pipe(Effect.catchTags({ PlatformError: (error) => Effect.fail(storageError(error)) }));
      return hosts.get(instanceId)!;
    },
  );

  const refresh: MeshSsh["Service"]["refresh"] = Effect.gen(function* () {
    if (!supported) return yield* unsupported();
    const servers = yield* pairedServers;
    // An offline server or a chat-only grant keeps its earlier alias, or gets none.
    const served = yield* Effect.forEach(
      servers,
      (server) =>
        control.sshInfo(server.instance_id).pipe(
          Effect.map((hostKey) => [server.instance_id, hostKey] as const),
          Effect.option,
        ),
      { concurrency: 4 },
    );
    yield* locked(
      Effect.gen(function* () {
        const pins = new Map(yield* readPins);
        for (const entry of served) {
          if (entry._tag === "Some") yield* pinFresh(pins, ...entry.value);
        }
        yield* write(servers, pins);
      }),
    ).pipe(Effect.catchTags({ PlatformError: (error) => Effect.fail(storageError(error)) }));
    return yield* status;
  }).pipe(Effect.withSpan("MeshSsh.refresh"));

  const prune: MeshSsh["Service"]["prune"] = Effect.gen(function* () {
    if (!supported) return;
    // Nothing to remove when no alias was ever written.
    if (!(yield* fs.exists(managedConfig))) return;
    const servers = yield* pairedServers;
    yield* locked(Effect.flatMap(readPins, (pins) => write(servers, pins)));
  }).pipe(
    Effect.catch((cause) => Effect.logWarning("Could not remove a Mesh SSH alias", { cause })),
    Effect.withSpan("MeshSsh.prune"),
  );

  return MeshSsh.of({ status, refresh, aliasFor, prune });
});

export const layer = Layer.effect(MeshSsh, make);
