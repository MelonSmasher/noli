// oxlint-disable effecttsgo/node-builtin-import -- random temporary names and the home key from node:crypto; Effect has neither.
import * as NodeCrypto from "node:crypto";

import { MeshError, type MeshSshConfigState, type MeshSshStatus } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import { resolveSelfInvocation, selfInvocationArgs } from "@noli/shared/nodeRuntime";
import { windowsSystem32Path } from "@noli/shared/windowsSystem";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import type * as PlatformError from "effect/PlatformError";
import * as Semaphore from "effect/Semaphore";
import { lock as lockFile } from "proper-lockfile";

import { makeOwnerOnly, WindowsTool } from "../ownerOnlyDirectory.ts";
import * as MeshControl from "./MeshControl.ts";
import * as MeshPaths from "./MeshPaths.ts";
import { sshProxyArgs } from "./sshProxy.ts";

/** Starts the block this app keeps first in `~/.ssh/config`. */
export const MESH_SSH_INCLUDE_MARKER = "# Noli Mesh SSH aliases (managed; paired machines only)";

const INSTANCE_ID = /^[0-9a-f]{64}$/;
const PIN_LINE = /^noli-([0-9a-f]{64}) (ssh-ed25519 [A-Za-z0-9+/]+=*)$/;
// The alias chosen when the key was first pinned; `off` while the server refuses this device SSH.
const ALIAS_LINE = /^# noli-alias ([0-9a-f]{64}) (noli-[a-z0-9-]+)( off)?$/;
const HOST_LINE = /^Host (\S+)$/gm;
// SSH string "ssh-ed25519" then the length of exactly one 32-byte public key.
const ED25519_BLOB_PREFIX = Buffer.from("\0\0\0\x0bssh-ed25519\0\0\0\x20", "latin1");
const CONTROL_CHARACTER = /[\0-\x1f\x7f]/;
// ssh_config expands these in file paths; a path holding one is refused, not escaped.
const CONFIG_PATH_UNSAFE = /[%$~*?[\]{}"\\]/;
// Every file Noli names in a Windows SSH configuration starts at `~`, so only the ProxyCommand holds
// a local path. cmd.exe, which runs the desktop's launcher, expands `%` even inside quotes.
const WINDOWS_COMMAND_UNSAFE = /[%"]/;
const UTF8_BOM = Buffer.from([0xef, 0xbb, 0xbf]);
// Another process (`noli mesh ssh-config`, a second home's server) may hold the lock for a write.
const LOCK_OPTIONS = {
  realpath: false,
  stale: 10_000,
  retries: { retries: 50, factor: 1, minTimeout: 100, maxTimeout: 100 },
} as const;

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
 * `noli-<name>` from the server's name in lowercase letters, digits and dashes, unless another
 * alias has it: then with the start of the instance id, and last with this home's key.
 */
export const chooseMeshSshHost = (
  server: { readonly instanceId: string; readonly name: string },
  taken: ReadonlySet<string>,
  homeKey: string,
) => {
  const slug =
    server.name
      .normalize("NFKD")
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 40) || server.instanceId.slice(0, 12);
  const candidates = [
    `noli-${slug}`,
    `noli-${slug}-${server.instanceId.slice(0, 8)}`,
    `noli-${slug}-${server.instanceId.slice(0, 8)}-${homeKey.slice(0, 6)}`,
  ];
  return candidates.find((candidate) => !taken.has(candidate)) ?? candidates.at(-1)!;
};

// OpenSSH expands `%` tokens in ProxyCommand before the shell sees it, so a literal one doubles.
const proxyArgument = (value: string) =>
  `'${value.replaceAll("%", "%%").replaceAll("'", `'\\''`)}'`;

/**
 * Windows' OpenSSH starts a ProxyCommand itself, with no shell: a program and its arguments, in
 * double quotes. Git for Windows' own `ssh` hands the same line to its `sh`, which reads it alike.
 */
const windowsCommand = (words: ReadonlyArray<string>) => words.map((word) => `"${word}"`).join(" ");

/**
 * One alias. Every way to authenticate other than the helper's pinned pairing is off, and every
 * option a user's `Host *` could set to break a remote editor is set first here.
 */
const renderHost = (input: {
  readonly host: string;
  readonly instanceId: string;
  readonly proxyCommand: string;
  readonly knownHostsFile: string;
  readonly windows: boolean;
}) =>
  [
    `Host ${input.host}`,
    // Windows 10 and Server 2022 ship OpenSSH 8.1, where an option it does not know (here
    // KnownHostsCommand) is an error.
    ...(input.windows ? ["    IgnoreUnknown *"] : []),
    `    HostName noli-${input.instanceId}`,
    "    User noli",
    "    Port 22",
    `    ProxyCommand ${input.proxyCommand}`,
    "    ProxyJump none",
    `    HostKeyAlias noli-${input.instanceId}`,
    "    HostKeyAlgorithms ssh-ed25519",
    "    StrictHostKeyChecking yes",
    `    UserKnownHostsFile "${input.knownHostsFile}"`,
    "    GlobalKnownHostsFile /dev/null",
    "    KnownHostsCommand none",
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
    "    RemoteCommand none",
    "    RequestTTY no",
    "    ControlMaster no",
    "    ControlPath none",
    "    ControlPersist no",
    "    ConnectTimeout 30",
    "",
  ].join("\n");

interface Entry {
  /** Undefined only for a pin written before aliases were stored. */
  readonly host: string | undefined;
  readonly key: string;
  readonly enabled: boolean;
}
type Pins = Map<string, Entry>;

const parsePins = (text: string): Pins => {
  const aliases = new Map<string, { host: string; enabled: boolean }>();
  const keys = new Map<string, string>();
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    const alias = ALIAS_LINE.exec(line);
    if (alias !== null)
      aliases.set(alias[1]!, { host: alias[2]!, enabled: alias[3] === undefined });
    const pin = PIN_LINE.exec(line);
    if (pin !== null) keys.set(pin[1]!, pin[2]!);
  }
  return new Map(
    [...keys].map(([instanceId, key]) => {
      const alias = aliases.get(instanceId);
      return [instanceId, { host: alias?.host, key, enabled: alias?.enabled ?? true }] as const;
    }),
  );
};

/**
 * `current` and `outdated` (an earlier build's block, still first) both count as agreed to.
 * `moved`: Noli's marker is in the file, but its block is not first or its lines were changed.
 */
type ConfigState = "current" | "outdated" | "absent" | "moved" | "linked";

const STATUS_CONFIG: Record<ConfigState, MeshSshConfigState> = {
  current: "included",
  outdated: "included",
  absent: "absent",
  moved: "moved",
  linked: "linked",
};

export class MeshSsh extends Context.Service<
  MeshSsh,
  {
    readonly status: Effect.Effect<MeshSshStatus>;
    /**
     * Writes an alias for every paired server whose SSH host key the helper serves now, and adds
     * the block to `~/.ssh/config`: the user asked for this, so it is their agreement.
     */
    readonly refresh: Effect.Effect<MeshSshStatus, MeshError>;
    /**
     * The OpenSSH alias of one paired server, written first if needed. Fails with
     * `ssh_config_consent` until the user has agreed to the block in `~/.ssh/config`, and again
     * when that block is no longer first.
     */
    readonly aliasFor: (instanceId: string) => Effect.Effect<string, MeshError>;
    /** Drops the aliases of servers that are no longer paired. Never fails. */
    readonly prune: Effect.Effect<void>;
    /**
     * Rewrites this home's aliases from what is stored, with no helper: the launcher in their
     * ProxyCommand may have moved since the last run. Never fails.
     */
    readonly rewrite: Effect.Effect<void>;
  }
>()("noli/mesh/MeshSsh") {}

type PairedServer = { readonly instance_id: string; readonly name: string };
/** `add`: the user agreed. `require`: fail without the block. `keep`: never add one. */
type IncludeMode = "add" | "require" | "keep";

const make = Effect.gen(function* () {
  const control = yield* MeshControl.MeshControl;
  const paths = yield* MeshPaths.MeshPaths;
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const home = yield* HostProcess.HomeDirectory;
  const userId = yield* HostProcess.UserId;
  const environment = yield* HostProcess.Environment;
  const windows = (yield* HostProcess.Platform) === "win32";
  const windowsTool = yield* WindowsTool;
  const invocation = yield* resolveSelfInvocation();
  const semaphore = yield* Semaphore.make(1);

  // Each home keeps its own aliases and pins, so two homes of one user never drop each other's.
  const homeKey = NodeCrypto.createHash("sha256").update(paths.stateDir).digest("hex").slice(0, 16);
  const sshDirectory = path.join(home, ".ssh");
  const managedRoot = path.join(sshDirectory, "noli");
  const homeDirectory = path.join(managedRoot, homeKey);
  const hostsFile = path.join(homeDirectory, "hosts.conf");
  const knownHostsFile = path.join(homeDirectory, "known_hosts");
  const userConfig = path.join(sshDirectory, "config");
  const blockLines = (included: string) => [
    MESH_SSH_INCLUDE_MARKER,
    // Scoped to the aliases, then back to the top-level context the user's lines start in.
    "Host noli-*",
    `    Include "${included}"`,
    "Host *",
  ];
  // How the configuration names a file of this home. On Windows from `~`, which every OpenSSH there
  // reads alike: an older one takes `C:/…` in an Include for a path under `~/.ssh`.
  const configPath = (...parts: ReadonlyArray<string>) =>
    windows ? ["~/.ssh/noli", ...parts].join("/") : path.join(managedRoot, ...parts);
  const currentBlock = blockLines(configPath("*", "hosts.conf"));
  const includeBlock = [...currentBlock, ""].join("\n");
  // Windows editors save a file with one kind of line ending, so the block may come back as CRLF.
  const lineEndings = windows ? ["\n", "\r\n"] : ["\n"];
  const includeBytes = lineEndings.map((ending) =>
    Buffer.from([...currentBlock, ""].join(ending), "utf8"),
  );
  // The only blocks Noli ever wrote, today's and an earlier build's. In latin1, one character per byte.
  const writtenBlocks = lineEndings.flatMap((ending) =>
    [currentBlock, blockLines(configPath("config"))].map((block) =>
      block.map((line) => Buffer.from(`${line}${ending.slice(0, -1)}`, "utf8").toString("latin1")),
    ),
  );

  /** The line where the first block exactly as Noli wrote it starts, or -1. */
  const findBlock = (lines: ReadonlyArray<string>) =>
    lines.findIndex((_, start) =>
      writtenBlocks.some((block) => block.every((line, index) => lines[start + index] === line)),
    );

  /** The user's own bytes. A block with a changed line is not Noli's to cut, so it stays. */
  const withoutBlock = (bytes: Buffer) => {
    const lines = bytes.toString("latin1").split("\n");
    const start = findBlock(lines);
    if (start < 0) return bytes;
    // Below the top, its `Host *` stays: it keeps the lines after it out of the user's Host above.
    return Buffer.from(lines.toSpliced(start, start === 0 ? 4 : 3).join("\n"), "latin1");
  };

  const rejected = (detail: string) => new MeshError({ reason: "rejected", detail });
  const unsafe = (detail: string) =>
    rejected(`Noli did not change the SSH configuration: ${detail}`);
  const storageError = (cause: { readonly message: string }) =>
    rejected(`Could not write the SSH configuration for paired machines: ${cause.message}`);

  const readText = (file: string) =>
    fs.readFileString(file).pipe(
      Effect.catchIf(
        (error) => error.reason._tag === "NotFound",
        () => Effect.succeed(""),
      ),
    );

  const lstat = (file: string) =>
    fs.lstat(file).pipe(
      Effect.asSome,
      Effect.catchIf(
        (error) => error.reason._tag === "NotFound",
        () => Effect.succeed(Option.none<FileSystem.File.Info>()),
      ),
    );

  const ownedByUser = (info: FileSystem.File.Info) =>
    userId === undefined || Option.getOrElse(info.uid, () => userId) === userId;

  // Folders this process already closed to other Windows accounts, which takes three processes.
  const closed = new Set<string>();

  /** A folder of the user's own; Noli's own folders are also kept owner-only. */
  const ensureDirectory = Effect.fnUntraced(function* (directory: string, managed: boolean) {
    // Another home or process may create it at the same moment.
    const created = yield* fs.makeDirectory(directory, { mode: 0o700 }).pipe(
      Effect.as(true),
      Effect.catchIf(
        (error) => error.reason._tag === "AlreadyExists",
        () => Effect.succeed(false),
      ),
    );
    const info = yield* fs.lstat(directory);
    if (info.type !== "Directory") {
      return yield* unsafe(`${directory} is not a folder, or is a link.`);
    }
    if (!ownedByUser(info)) return yield* unsafe(`${directory} belongs to another user.`);
    if (windows) {
      // Mode bits say nothing here. `~/.ssh` has the profile's access, which lets no other account
      // in, and OpenSSH itself refuses a configuration someone else could write.
      if (managed && (created || !closed.has(directory))) {
        yield* makeOwnerOnly(directory).pipe(
          Effect.provideService(HostProcess.Platform, "win32"),
          Effect.provideService(WindowsTool, windowsTool),
          Effect.provideService(FileSystem.FileSystem, fs),
        );
        closed.add(directory);
      }
    } else if (managed) {
      // Created under the user's umask.
      if ((info.mode & 0o777) !== 0o700) yield* fs.chmod(directory, 0o700);
    } else if ((info.mode & 0o022) !== 0) {
      return yield* unsafe(`others can write to ${directory}.`);
    }
  });

  /** Replacing by rename would cut a link or a second hard link loose, and a foreign file is not ours. */
  const replaceableFile = Effect.fnUntraced(function* (file: string) {
    const info = yield* lstat(file);
    if (Option.isNone(info)) return Option.none<number>();
    if (info.value.type !== "File") return yield* unsafe(`${file} is not a plain file.`);
    if (!ownedByUser(info.value)) return yield* unsafe(`${file} belongs to another user.`);
    if (Option.getOrElse(info.value.nlink, () => 1n) > 1n) {
      return yield* unsafe(`${file} has another hard link.`);
    }
    return Option.some(info.value.mode & 0o777);
  });

  const replaceFile = Effect.fnUntraced(function* (
    file: string,
    content: Uint8Array,
    mode: number,
    stagedAs = file,
  ) {
    const temporary = `${stagedAs}.${NodeCrypto.randomUUID()}.tmp`;
    yield* Effect.gen(function* () {
      yield* fs.writeFile(temporary, content, { flag: "wx", mode });
      yield* fs.chmod(temporary, mode);
      yield* fs.rename(temporary, file);
    }).pipe(Effect.tapError(() => fs.remove(temporary).pipe(Effect.ignore)));
  });

  const writeManaged = Effect.fnUntraced(function* (file: string, content: string) {
    yield* replaceableFile(file);
    // No write when nothing changed.
    if ((yield* readText(file)) !== content) {
      yield* replaceFile(file, new TextEncoder().encode(content), 0o600);
    }
  });

  const readPins = Effect.map(readText(knownHostsFile), parsePins);

  const readConfig = Effect.gen(function* () {
    const info = yield* lstat(userConfig);
    const bytes = Option.isNone(info)
      ? Buffer.alloc(0)
      : Buffer.from(
          yield* fs.readFile(userConfig).pipe(
            Effect.catchIf(
              // A dangling link reads as missing.
              (error) => error.reason._tag === "NotFound",
              () => Effect.succeed(new Uint8Array()),
            ),
          ),
        );
    const linked = Option.exists(info, (value) => value.type === "SymbolicLink");
    const state: ConfigState = includeBytes.some((block) =>
      bytes.subarray(0, block.length).equals(block),
    )
      ? "current"
      : linked
        ? "linked"
        : !bytes.includes(MESH_SSH_INCLUDE_MARKER)
          ? "absent"
          : findBlock(bytes.toString("latin1").split("\n")) === 0
            ? "outdated"
            : "moved";
    return { state, bytes };
  });

  const configRefusal = (state: "absent" | "moved" | "linked") =>
    state === "linked"
      ? rejected(
          `~/.ssh/config is a link, so Noli did not change it. Put these lines at its top:\n${includeBlock}`,
        )
      : new MeshError({
          reason: "ssh_config_consent",
          detail:
            state === "absent"
              ? "Noli needs to add a few lines to ~/.ssh/config before editors and terminals can reach paired machines."
              : "Noli's lines in ~/.ssh/config are no longer first, or were changed. Noli needs to put them back at its top before editors and terminals can reach paired machines.",
        });

  /** Before anything else is written: OpenSSH keeps the first value it reads. */
  const ensureInclude = Effect.fnUntraced(function* (mode: IncludeMode) {
    const { state, bytes } = yield* readConfig;
    if (state === "current") return;
    if (state !== "outdated") {
      if (mode === "keep") return;
      if (mode === "require" || state === "linked") return yield* configRefusal(state);
    }
    const kept = yield* replaceableFile(userConfig);
    // Windows OpenSSH skips a byte order mark at the start of the file, and only there.
    const own =
      windows && bytes.subarray(0, UTF8_BOM.length).equals(UTF8_BOM)
        ? bytes.subarray(UTF8_BOM.length)
        : bytes;
    // The block ends its lines as the user's file does.
    const block = includeBytes[own.includes("\r\n") ? includeBytes.length - 1 : 0]!;
    yield* replaceFile(
      userConfig,
      Buffer.concat([block, withoutBlock(own)]),
      Option.getOrElse(kept, () => 0o600),
      // A Windows file keeps the access it was created with, so it starts in the owner-only folder.
      windows ? path.join(managedRoot, "config") : userConfig,
    );
  });

  /** Hosts other homes of this user wrote, so a new alias never shadows one of theirs. */
  const otherHomesHosts = Effect.gen(function* () {
    const entries = yield* fs.readDirectory(managedRoot);
    const texts = yield* Effect.forEach(
      entries.filter((entry) => entry !== homeKey && entry !== "lock"),
      (entry) =>
        fs
          .readFileString(path.join(managedRoot, entry, "hosts.conf"))
          .pipe(Effect.orElseSucceed(() => "")),
    );
    return texts.flatMap((text) => [...text.matchAll(HOST_LINE)].map((match) => match[1]!));
  });

  const launcher = environment.NOLI_CLI_PATH?.trim();
  // The desktop's `noli` shim outlives the AppImage mount a running build sits in.
  const stableLauncher =
    launcher !== undefined &&
    path.isAbsolute(launcher) &&
    (yield* fs.exists(launcher).pipe(Effect.orElseSucceed(() => false)))
      ? launcher
      : undefined;
  const proxyWords = (instanceId: string) =>
    stableLauncher === undefined
      ? [
          invocation.command,
          ...selfInvocationArgs(invocation, sshProxyArgs(paths.controlPath, instanceId)),
        ]
      : [stableLauncher, ...sshProxyArgs(paths.controlPath, instanceId)];
  const windowsProxyCommand = (instanceId: string) => {
    const command = windowsCommand(proxyWords(instanceId));
    // Only a script needs Node, which the desktop's Electron binary must be told to act as.
    return stableLauncher !== undefined || invocation.entrypoint === undefined
      ? command
      : `${windowsCommand([windowsSystem32Path(environment, "cmd.exe")])} /d /s /c "set ELECTRON_RUN_AS_NODE=1&& ${command}"`;
  };
  const posixProxyCommand = (instanceId: string) =>
    stableLauncher === undefined
      ? // Desktop builds run the CLI with the Electron binary, which needs this to act as Node.
        [
          "/usr/bin/env",
          "ELECTRON_RUN_AS_NODE=1",
          ...proxyWords(instanceId).map(proxyArgument),
        ].join(" ")
      : proxyWords(instanceId).map(proxyArgument).join(" ");
  const proxyCommand = windows ? windowsProxyCommand : posixProxyCommand;
  // ssh_config reads each line raw, and expands tokens in file paths: refused, never escaped.
  const unwritable =
    [...proxyWords("0".repeat(64)), homeDirectory].some((value) => CONTROL_CHARACTER.test(value)) ||
    (windows
      ? proxyWords("0".repeat(64)).some((word) => WINDOWS_COMMAND_UNSAFE.test(word))
      : CONFIG_PATH_UNSAFE.test(managedRoot));

  /** One writer at a time across processes and homes: they share `~/.ssh/config`. */
  const locked = <A>(effect: Effect.Effect<A, MeshError | PlatformError.PlatformError>) =>
    semaphore
      .withPermits(1)(
        Effect.gen(function* () {
          yield* ensureDirectory(sshDirectory, false);
          yield* ensureDirectory(managedRoot, true);
          return yield* Effect.acquireUseRelease(
            Effect.tryPromise({
              try: () =>
                lockFile(managedRoot, {
                  ...LOCK_OPTIONS,
                  lockfilePath: path.join(managedRoot, "lock"),
                  // Losing the lock mid-write is harmless: every write is one rename.
                  onCompromised: () => {},
                }),
              catch: () =>
                rejected("Another Noli is writing the SSH configuration. Try again in a moment."),
            }),
            () => effect,
            (release) => Effect.promise(() => release().catch(() => undefined)),
          );
        }),
      )
      .pipe(
        Effect.mapError((error) => (error._tag === "PlatformError" ? storageError(error) : error)),
      );

  /**
   * Rewrites this home's managed files from `pins`, keeping only paired servers (all of them
   * when `servers` is undefined). A server that is no longer paired loses its alias and pin.
   */
  const write = Effect.fnUntraced(function* (
    servers: ReadonlyArray<PairedServer> | undefined,
    pins: Pins,
    include: IncludeMode,
  ) {
    if (unwritable) {
      return yield* rejected(
        "Noli's install or home folder path has characters an SSH configuration cannot hold.",
      );
    }
    yield* ensureInclude(include);
    const paired =
      servers === undefined
        ? undefined
        : new Map(servers.map((server) => [server.instance_id, server.name] as const));
    const kept = [...pins]
      .filter(([instanceId]) => INSTANCE_ID.test(instanceId) && (paired?.has(instanceId) ?? true))
      .toSorted(([a], [b]) => a.localeCompare(b));
    const taken = new Set(yield* otherHomesHosts);
    for (const [, entry] of kept) if (entry.host !== undefined) taken.add(entry.host);
    const next: Pins = new Map();
    for (const [instanceId, entry] of kept) {
      const host =
        entry.host ??
        chooseMeshSshHost({ instanceId, name: paired?.get(instanceId) ?? "" }, taken, homeKey);
      taken.add(host);
      next.set(instanceId, { ...entry, host });
    }

    const hosts = [
      "# Written by Noli: an alias for each paired machine, reached only through Noli Mesh.",
      "# Rewritten whenever pairings change; edits here are lost.",
      "",
      ...[...next]
        .filter(([, entry]) => entry.enabled)
        .map(([instanceId, entry]) =>
          renderHost({
            host: entry.host!,
            instanceId,
            proxyCommand: proxyCommand(instanceId),
            knownHostsFile: configPath(homeKey, "known_hosts"),
            windows,
          }),
        ),
    ].join("\n");
    const knownHosts = [...next]
      .map(
        ([instanceId, entry]) =>
          `# noli-alias ${instanceId} ${entry.host!}${entry.enabled ? "" : " off"}\n` +
          `noli-${instanceId} ${entry.key}\n`,
      )
      .join("");

    yield* ensureDirectory(homeDirectory, true);
    yield* writeManaged(knownHostsFile, knownHosts);
    yield* writeManaged(hostsFile, hosts);
    return next;
  });

  const pairedServers = control.status.pipe(
    Effect.map((status) => status.servers),
    Effect.mapError(MeshControl.toMeshError),
  );

  const status: MeshSsh["Service"]["status"] = Effect.gen(function* () {
    const { state } = yield* readConfig;
    const pins = yield* readPins;
    // While the helper is down, what was written still stands.
    const servers = yield* Effect.option(pairedServers);
    const paired = Option.map(servers, (list) => new Set(list.map((server) => server.instance_id)));
    return {
      supported: true,
      config: STATUS_CONFIG[state],
      includeLines: includeBlock,
      aliases: [...pins]
        .filter(
          ([instanceId, entry]) =>
            entry.enabled &&
            entry.host !== undefined &&
            Option.getOrElse(
              Option.map(paired, (set) => set.has(instanceId)),
              () => true,
            ),
        )
        .toSorted(([a], [b]) => a.localeCompare(b))
        .map(([instanceId, entry]) => ({ instanceId, host: entry.host! })),
    };
  }).pipe(
    Effect.orElseSucceed(() => ({
      supported: true,
      config: "absent" as const,
      includeLines: includeBlock,
      aliases: [],
    })),
  );

  /** A host key for a server that serves one now; a pin is never replaced. */
  const pinFresh = Effect.fnUntraced(function* (pins: Pins, instanceId: string, hostKey: string) {
    if (!isEd25519HostKey(hostKey)) {
      return yield* rejected("The paired machine served an SSH host key Noli cannot pin.");
    }
    const pinned = pins.get(instanceId);
    if (pinned !== undefined && pinned.key !== hostKey) {
      return yield* rejected(
        "The paired machine's SSH host key changed. Forget the machine and pair with it again.",
      );
    }
    pins.set(instanceId, { host: pinned?.host, key: hostKey, enabled: true });
  });

  /** A server that serves this device no SSH loses its alias; its pin stays, so a new key is still refused. */
  const disable = (pins: Pins, instanceId: string) => {
    const entry = pins.get(instanceId);
    if (entry !== undefined) pins.set(instanceId, { ...entry, enabled: false });
    return entry !== undefined;
  };

  const refusesSsh = (error: MeshControl.MeshControlError) =>
    error._tag === "MeshHelperChatOnlyError" ||
    error._tag === "MeshHelperDeniedError" ||
    error._tag === "MeshHelperSshUnsupportedError";

  const aliasFor: MeshSsh["Service"]["aliasFor"] = Effect.fn("MeshSsh.aliasFor")(
    function* (instanceId) {
      const servers = yield* pairedServers;
      if (!servers.some((server) => server.instance_id === instanceId)) {
        return yield* rejected("This machine is not paired with that machine.");
      }
      const { state } = yield* readConfig.pipe(Effect.mapError(storageError));
      if (state === "absent" || state === "moved" || state === "linked") {
        return yield* configRefusal(state);
      }
      const hostKey = yield* control.sshInfo(instanceId).pipe(
        Effect.tapError((error) =>
          refusesSsh(error)
            ? locked(
                Effect.flatMap(readPins, (pins) =>
                  disable(pins, instanceId) ? write(servers, pins, "keep") : Effect.void,
                ),
              ).pipe(Effect.ignore)
            : Effect.void,
        ),
        Effect.mapError(MeshControl.toMeshError),
      );
      const pins = yield* locked(
        Effect.gen(function* () {
          const pins = new Map(yield* readPins);
          yield* pinFresh(pins, instanceId, hostKey);
          return yield* write(servers, pins, "require");
        }),
      );
      return pins.get(instanceId)!.host!;
    },
  );

  const refresh: MeshSsh["Service"]["refresh"] = Effect.gen(function* () {
    const servers = yield* pairedServers;
    const served = yield* Effect.forEach(
      servers,
      (server) =>
        control.sshInfo(server.instance_id).pipe(
          Effect.result,
          Effect.map((result) => [server.instance_id, result] as const),
        ),
      { concurrency: 4 },
    );
    yield* locked(
      Effect.gen(function* () {
        const pins = new Map(yield* readPins);
        for (const [instanceId, result] of served) {
          if (result._tag === "Success") {
            // One server's changed key must not keep the others unreachable; opening it says so.
            yield* pinFresh(pins, instanceId, result.success).pipe(
              Effect.catch((cause) =>
                Effect.logWarning("Did not pin a paired machine's SSH host key", { cause }),
              ),
            );
          }
          // An offline server keeps the alias it had, or gets none.
          else if (refusesSsh(result.failure)) disable(pins, instanceId);
        }
        yield* write(servers, pins, "add");
      }),
    );
    return yield* status;
  }).pipe(Effect.withSpan("MeshSsh.refresh"));

  const written = fs.exists(knownHostsFile).pipe(Effect.orElseSucceed(() => false));

  const prune: MeshSsh["Service"]["prune"] = Effect.gen(function* () {
    // Nothing to remove when no alias was ever written.
    if (!(yield* written)) return;
    const servers = yield* pairedServers;
    yield* locked(Effect.flatMap(readPins, (pins) => write(servers, pins, "keep")));
  }).pipe(
    Effect.catch((cause) => Effect.logWarning("Could not remove a Mesh SSH alias", { cause })),
    Effect.withSpan("MeshSsh.prune"),
  );

  const rewrite: MeshSsh["Service"]["rewrite"] = Effect.gen(function* () {
    if (!(yield* written)) return;
    yield* locked(Effect.flatMap(readPins, (pins) => write(undefined, pins, "keep")));
  }).pipe(
    Effect.catch((cause) => Effect.logWarning("Could not rewrite the Mesh SSH aliases", { cause })),
    Effect.withSpan("MeshSsh.rewrite"),
  );

  return MeshSsh.of({ status, refresh, aliasFor, prune, rewrite });
});

export const layer = Layer.effect(MeshSsh, make);
