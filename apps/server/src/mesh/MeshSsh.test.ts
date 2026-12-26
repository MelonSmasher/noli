// oxlint-disable effecttsgo/node-builtin-import -- the tests stage real SSH config files in a temp home and run real ssh and sh.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import { WindowsTool } from "../ownerOnlyDirectory.ts";
import * as MeshControl from "./MeshControl.ts";
import * as MeshControlTestkit from "./MeshControl.testkit.ts";
import * as MeshPaths from "./MeshPaths.ts";
import * as MeshSsh from "./MeshSsh.ts";

const BUILD_BOX = "a".repeat(64);
const LAPTOP = "b".repeat(64);
const CHAT_ONLY = "c".repeat(64);
// Quotes and percent signs must survive both OpenSSH's token expansion and the shell.
const CONTROL = "/run/user/1000/noli mesh/it's%h.sock";
const WINDOWS_CONTROL = "C:\\Users\\R&D\\.noli\\userdata\\mesh.sock";
const EXECUTABLE = "/opt/Noli/noli";
const HAS_SSH = NodeFS.existsSync("/usr/bin/ssh");

const hostKey = (byte: number) =>
  `ssh-ed25519 ${Buffer.concat([
    Buffer.from("\0\0\0\x0bssh-ed25519\0\0\0\x20", "latin1"),
    Buffer.alloc(32, byte),
  ]).toString("base64")}`;

interface Fixture {
  servers: Array<{ instance_id: string; peer_id: string; name: string }>;
  keys: Map<string, string>;
  helperDown: boolean;
  /** What the helper says of a server that serves no key. */
  refusal: string;
}

const newFixture = (): Fixture => ({
  servers: [
    { instance_id: BUILD_BOX, peer_id: "p1", name: "Build Box" },
    { instance_id: LAPTOP, peer_id: "p2", name: "laptop" },
    { instance_id: CHAT_ONLY, peer_id: "p3", name: "Phone relay" },
  ],
  keys: new Map([
    [BUILD_BOX, hostKey(1)],
    [LAPTOP, hostKey(2)],
  ]),
  helperDown: false,
  refusal: "the paired server does not allow SSH for this device",
});

const helperStatus = (fixture: Fixture): MeshControl.HelperStatus => ({
  enabled: true,
  state: "online",
  auth_url: null,
  error: null,
  instance_id: "this-machine",
  name: "this-machine",
  peers: [],
  servers: fixture.servers,
  controllers: [],
  pairings: [],
});

/** One Noli home's alias manager over the temporary `home`, never the real `~/.ssh`. */
const sshFor = (
  home: string,
  fixture: Fixture,
  options: {
    readonly stateDir?: string;
    readonly controlPath?: string;
    readonly environment?: NodeJS.ProcessEnv;
    /** The System32 commands a Windows home ran. */
    readonly windows?: Array<ReadonlyArray<string>>;
    /** The script `noli` runs from, when it is not one executable. */
    readonly entrypoint?: string;
  } = {},
) =>
  MeshSsh.MeshSsh.pipe(
    Effect.provide(
      MeshSsh.layer.pipe(
        Layer.provide(
          Layer.mergeAll(
            MeshControlTestkit.layer(
              Effect.suspend(() =>
                fixture.helperDown
                  ? Effect.fail(new MeshControl.MeshHelperUnavailableError({}))
                  : Effect.succeed(helperStatus(fixture)),
              ),
              {
                sshInfo: (instanceId) => {
                  const key = fixture.keys.get(instanceId);
                  return key === undefined
                    ? Effect.fail(MeshControl.helperRefusal(fixture.refusal))
                    : Effect.succeed(key);
                },
              },
            ),
            Layer.succeed(
              MeshPaths.MeshPaths,
              MeshPaths.MeshPaths.of({
                stateDir: options.stateDir ?? NodePath.join(home, ".noli"),
                controlPath:
                  options.controlPath ??
                  (options.windows === undefined ? CONTROL : WINDOWS_CONTROL),
                ingressPath: "",
              }),
            ),
            Layer.succeed(HostProcess.HomeDirectory, home),
            Layer.succeed(HostProcess.Platform, options.windows === undefined ? "linux" : "win32"),
            Layer.succeed(WindowsTool, (tool, args) =>
              Effect.sync(() => {
                options.windows?.push([tool, ...args]);
                return tool === "whoami.exe" ? `"box\\me","S-1-5-21-1-2-3-1001"\r\n` : "";
              }),
            ),
            Layer.succeed(HostProcess.ExecutablePath, EXECUTABLE),
            Layer.succeed(HostProcess.IsExecutable, options.entrypoint === undefined),
            Layer.succeed(HostProcess.Arguments, [EXECUTABLE, options.entrypoint ?? EXECUTABLE]),
            Layer.succeed(HostProcess.Environment, options.environment ?? {}),
            NodeServices.layer,
          ),
        ),
      ),
    ),
  );

/** A temporary home, removed afterwards. */
const withHome = <A, E>(use: (home: string) => Effect.Effect<A, E>) =>
  Effect.acquireUseRelease(
    Effect.sync(() => NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-mesh-ssh-"))),
    use,
    (home) => Effect.sync(() => NodeFS.rmSync(home, { recursive: true, force: true })),
  );

const sshPath = (home: string, ...parts: Array<string>) => NodePath.join(home, ".ssh", ...parts);
const read = (home: string, ...parts: Array<string>) =>
  NodeFS.readFileSync(sshPath(home, ...parts), "utf8");

/** The one per-home folder under `~/.ssh/noli`. */
const homeFolders = (home: string) =>
  NodeFS.readdirSync(sshPath(home, "noli")).filter((entry) => entry !== "lock");
const managed = (home: string, file: "hosts.conf" | "known_hosts") => {
  const [folder, ...others] = homeFolders(home);
  expect(others).toEqual([]);
  return read(home, "noli", folder!, file);
};

const USER_CONFIG = [
  "# my own config\r",
  "User original",
  "Host ordinary",
  "  Port 2202",
  "Host *",
  "  StrictHostKeyChecking no",
  "  RemoteCommand tmux new -A",
  "  RequestTTY force",
  "  Port 2222",
  "# no trailing newline",
].join("\n");

const writeUserConfig = (home: string, content: string | Buffer = USER_CONFIG) => {
  NodeFS.mkdirSync(sshPath(home), { mode: 0o700, recursive: true });
  NodeFS.writeFileSync(sshPath(home, "config"), content, { mode: 0o644 });
};

const includeBlock = (home: string) =>
  [
    MeshSsh.MESH_SSH_INCLUDE_MARKER,
    "Host noli-*",
    `    Include "${home}/.ssh/noli/*/hosts.conf"`,
    "Host *",
    "",
  ].join("\n");

/** `ssh -G`: how OpenSSH itself reads an alias from `~/.ssh/config`, without connecting. */
const sshG = (home: string, host: string) =>
  new Map(
    NodeChildProcess.execFileSync("/usr/bin/ssh", ["-G", "-F", sshPath(home, "config"), host], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    })
      .trim()
      .split("\n")
      .map((line) => {
        const space = line.indexOf(" ");
        return [line.slice(0, space), line.slice(space + 1)] as const;
      }),
  );

describe("MeshSsh", () => {
  it.effect("writes an alias for each paired server and the Include once, leaving the rest", () =>
    withHome((home) =>
      Effect.gen(function* () {
        writeUserConfig(home);
        const ssh = yield* sshFor(home, newFixture());
        const status = yield* ssh.refresh;
        // The chat-only server serves no SSH, so it gets no alias.
        expect(status).toEqual({
          supported: true,
          config: "included",
          includeLines: includeBlock(home),
          aliases: [
            { instanceId: BUILD_BOX, host: "noli-build-box" },
            { instanceId: LAPTOP, host: "noli-laptop" },
          ],
        });
        expect(read(home, "config")).toBe(`${includeBlock(home)}${USER_CONFIG}`);
        expect(NodeFS.statSync(sshPath(home, "config")).mode & 0o777).toBe(0o644);

        const [folder] = homeFolders(home);
        const knownHostsFile = sshPath(home, "noli", folder!, "known_hosts");
        const aliases = managed(home, "hosts.conf");
        expect(aliases).toContain(
          [
            "Host noli-build-box",
            `    HostName noli-${BUILD_BOX}`,
            "    User noli",
            "    Port 22",
            `    ProxyCommand /usr/bin/env ELECTRON_RUN_AS_NODE=1 '${EXECUTABLE}' 'mesh' 'ssh-proxy' '--control' '/run/user/1000/noli mesh/it'\\''s%%h.sock' '${BUILD_BOX}'`,
            "    ProxyJump none",
            `    HostKeyAlias noli-${BUILD_BOX}`,
            "    HostKeyAlgorithms ssh-ed25519",
            "    StrictHostKeyChecking yes",
            `    UserKnownHostsFile "${knownHostsFile}"`,
            "    GlobalKnownHostsFile /dev/null",
            "    KnownHostsCommand none",
          ].join("\n"),
        );
        expect(aliases).toContain("    RemoteCommand none\n    RequestTTY no\n");
        expect(aliases).toContain("Host noli-laptop\n");
        expect(aliases).not.toContain(CHAT_ONLY);
        expect(managed(home, "known_hosts")).toBe(
          `# noli-alias ${BUILD_BOX} noli-build-box\nnoli-${BUILD_BOX} ${hostKey(1)}\n` +
            `# noli-alias ${LAPTOP} noli-laptop\nnoli-${LAPTOP} ${hostKey(2)}\n`,
        );
        expect(NodeFS.statSync(sshPath(home, "noli")).mode & 0o777).toBe(0o700);
        expect(NodeFS.statSync(sshPath(home, "noli", folder!)).mode & 0o777).toBe(0o700);
        expect(NodeFS.statSync(knownHostsFile).mode & 0o777).toBe(0o600);

        // Idempotent: a second refresh changes nothing and adds no second Include.
        yield* ssh.refresh;
        expect(read(home, "config")).toBe(`${includeBlock(home)}${USER_CONFIG}`);
        expect(managed(home, "hosts.conf")).toBe(aliases);
      }),
    ),
  );

  it.effect.skipIf(!HAS_SSH)(
    "keeps the user's own Host * options out of an alias, as OpenSSH reads it",
    () =>
      withHome((home) =>
        Effect.gen(function* () {
          writeUserConfig(home);
          yield* (yield* sshFor(home, newFixture())).refresh;
          const alias = sshG(home, "noli-build-box");
          expect(alias.get("user")).toBe("noli");
          expect(alias.get("port")).toBe("22");
          expect(alias.get("hostname")).toBe(`noli-${BUILD_BOX}`);
          expect(alias.get("hostkeyalias")).toBe(`noli-${BUILD_BOX}`);
          expect(alias.get("stricthostkeychecking")).toBe("true");
          expect(alias.get("requesttty")).toBe("false");
          expect(alias.has("remotecommand")).toBe(false);
          expect(alias.get("batchmode")).toBe("yes");
          expect(alias.get("identityfile")).toBe("none");
          // The user's own hosts still read their own options.
          expect(sshG(home, "ordinary").get("port")).toBe("2202");
          expect(sshG(home, "ordinary").get("remotecommand")).toBe("tmux new -A");
        }),
      ),
  );

  it.effect.skipIf(!HAS_SSH)(
    "passes the ProxyCommand's arguments through OpenSSH and the shell unchanged",
    () =>
      withHome((home) =>
        Effect.gen(function* () {
          writeUserConfig(home);
          yield* (yield* sshFor(home, newFixture())).refresh;
          const proxyCommand = sshG(home, "noli-laptop").get("proxycommand")!;
          // OpenSSH expands `%` tokens when it connects; `%%` is a literal `%`.
          const expanded = proxyCommand.replaceAll("%%", "%");
          const argv = NodeChildProcess.execFileSync(
            "/bin/sh",
            ["-c", `printf '%s\\0' ${expanded}`],
            { encoding: "utf8" },
          )
            .split("\0")
            .slice(0, -1);
          expect(argv).toEqual([
            "/usr/bin/env",
            "ELECTRON_RUN_AS_NODE=1",
            EXECUTABLE,
            "mesh",
            "ssh-proxy",
            "--control",
            CONTROL,
            LAPTOP,
          ]);
        }),
      ),
  );

  it.effect("runs the proxy through the desktop's stable noli launcher when there is one", () =>
    withHome((home) =>
      Effect.gen(function* () {
        writeUserConfig(home);
        const shim = NodePath.join(home, "bin", "noli");
        NodeFS.mkdirSync(NodePath.dirname(shim));
        NodeFS.writeFileSync(shim, "#!/bin/sh\n", { mode: 0o755 });
        const fixture = newFixture();
        // An AppImage mount path: gone after a restart.
        yield* (yield* sshFor(home, fixture)).refresh;
        expect(managed(home, "hosts.conf")).toContain(`'${EXECUTABLE}' 'mesh' 'ssh-proxy'`);

        // The next run rewrites what is stored, without the helper.
        fixture.helperDown = true;
        yield* (yield* sshFor(home, fixture, { environment: { NOLI_CLI_PATH: shim } })).rewrite;
        const hosts = managed(home, "hosts.conf");
        expect(hosts).toContain(
          `    ProxyCommand '${shim}' 'mesh' 'ssh-proxy' '--control' '/run/user/1000/noli mesh/it'\\''s%%h.sock' '${BUILD_BOX}'`,
        );
        expect(hosts).not.toContain(EXECUTABLE);
        expect(hosts).toContain("Host noli-laptop\n");
      }),
    ),
  );

  it.effect("asks before its first change to ~/.ssh/config, and writes nothing until then", () =>
    withHome((home) =>
      Effect.gen(function* () {
        writeUserConfig(home);
        const ssh = yield* sshFor(home, newFixture());
        expect((yield* ssh.status).config).toBe("absent");
        const refused = yield* ssh.aliasFor(BUILD_BOX).pipe(Effect.flip);
        expect(refused.reason).toBe("ssh_config_consent");
        expect(read(home, "config")).toBe(USER_CONFIG);
        expect(NodeFS.existsSync(sshPath(home, "noli"))).toBe(false);
        // Nothing stored: a prune or a restart adds nothing either.
        yield* ssh.prune;
        yield* ssh.rewrite;
        expect(NodeFS.existsSync(sshPath(home, "noli"))).toBe(false);

        yield* ssh.refresh;
        expect(yield* ssh.aliasFor(BUILD_BOX)).toBe("noli-build-box");
      }),
    ),
  );

  it.effect("removes a server's alias and pin when its pairing goes", () =>
    withHome((home) =>
      Effect.gen(function* () {
        writeUserConfig(home);
        const fixture = newFixture();
        const ssh = yield* sshFor(home, fixture);
        yield* ssh.refresh;
        const userConfig = read(home, "config");

        fixture.servers = fixture.servers.filter((server) => server.instance_id !== BUILD_BOX);
        yield* ssh.prune;

        expect(managed(home, "hosts.conf")).not.toContain("noli-build-box");
        expect(managed(home, "hosts.conf")).toContain("Host noli-laptop\n");
        expect(managed(home, "known_hosts")).toBe(
          `# noli-alias ${LAPTOP} noli-laptop\nnoli-${LAPTOP} ${hostKey(2)}\n`,
        );
        expect(read(home, "config")).toBe(userConfig);
        expect((yield* ssh.status).aliases.map((alias) => alias.host)).toEqual(["noli-laptop"]);
      }),
    ),
  );

  it.effect("drops the alias of a server that now refuses SSH, and keeps its pin", () =>
    withHome((home) =>
      Effect.gen(function* () {
        writeUserConfig(home);
        const fixture = newFixture();
        const ssh = yield* sshFor(home, fixture);
        yield* ssh.refresh;

        // The host changed this device's grant to chat only.
        fixture.keys.delete(LAPTOP);
        const chatOnly = yield* ssh.aliasFor(LAPTOP).pipe(Effect.flip);
        expect(chatOnly.reason).toBe("chat_only");
        expect(managed(home, "hosts.conf")).not.toContain("noli-laptop");
        expect(managed(home, "known_hosts")).toContain(
          `# noli-alias ${LAPTOP} noli-laptop off\nnoli-${LAPTOP} ${hostKey(2)}\n`,
        );
        expect((yield* ssh.status).aliases.map((alias) => alias.host)).toEqual(["noli-build-box"]);
        // A restart does not bring it back.
        yield* ssh.rewrite;
        expect(managed(home, "hosts.conf")).not.toContain("noli-laptop");

        // Full control again: the same alias returns.
        fixture.keys.set(LAPTOP, hostKey(2));
        yield* ssh.refresh;
        expect(managed(home, "hosts.conf")).toContain("Host noli-laptop\n");
      }),
    ),
  );

  it.effect("never re-pins a host key that changed", () =>
    withHome((home) =>
      Effect.gen(function* () {
        writeUserConfig(home);
        const fixture = newFixture();
        const ssh = yield* sshFor(home, fixture);
        yield* ssh.refresh;
        fixture.keys.set(BUILD_BOX, hostKey(9));
        const changed = yield* ssh.aliasFor(BUILD_BOX).pipe(Effect.flip);
        expect(changed.detail).toContain("host key changed");
        expect(managed(home, "known_hosts")).toContain(`noli-${BUILD_BOX} ${hostKey(1)}\n`);

        // Nor does it keep the user from repairing the file for the other machines.
        writeUserConfig(home, `User bob\n${read(home, "config")}`);
        expect((yield* ssh.refresh).config).toBe("included");
        expect(yield* ssh.aliasFor(LAPTOP)).toBe("noli-laptop");
        expect(managed(home, "known_hosts")).toContain(`noli-${BUILD_BOX} ${hostKey(1)}\n`);
      }),
    ),
  );

  it.effect("keeps an alias's name when the server is renamed, and never takes another's", () =>
    withHome((home) =>
      Effect.gen(function* () {
        writeUserConfig(home);
        const fixture = newFixture();
        const ssh = yield* sshFor(home, fixture);
        yield* ssh.refresh;

        fixture.servers = fixture.servers.map((server) =>
          server.instance_id === BUILD_BOX ? { ...server, name: "laptop" } : server,
        );
        const status = yield* ssh.refresh;
        expect(status.aliases).toEqual([
          { instanceId: BUILD_BOX, host: "noli-build-box" },
          { instanceId: LAPTOP, host: "noli-laptop" },
        ]);

        const newcomer = "d".repeat(64);
        fixture.servers.push({ instance_id: newcomer, peer_id: "p4", name: "Laptop" });
        fixture.keys.set(newcomer, hostKey(4));
        expect(yield* ssh.aliasFor(newcomer)).toBe(`noli-laptop-${newcomer.slice(0, 8)}`);
      }),
    ),
  );

  it.effect("keeps two homes' aliases apart, with one Include, even when they write at once", () =>
    withHome((home) =>
      Effect.gen(function* () {
        writeUserConfig(home);
        const desktop = yield* sshFor(home, newFixture(), {
          stateDir: NodePath.join(home, ".noli"),
        });
        const headlessFixture = newFixture();
        headlessFixture.servers = [{ instance_id: LAPTOP, peer_id: "p2", name: "laptop" }];
        const headless = yield* sshFor(home, headlessFixture, {
          stateDir: NodePath.join(home, ".noli-headless"),
        });

        yield* Effect.all([desktop.refresh, headless.refresh, desktop.refresh], {
          concurrency: "unbounded",
        });

        expect(read(home, "config")).toBe(`${includeBlock(home)}${USER_CONFIG}`);
        expect(homeFolders(home)).toHaveLength(2);
        const desktopHosts = (yield* desktop.status).aliases.map((alias) => alias.host);
        const headlessHosts = (yield* headless.status).aliases.map((alias) => alias.host);
        expect(desktopHosts).toContain("noli-build-box");
        // Whichever home pinned the laptop first keeps its plain name; the other's never shadows it.
        expect(new Set([...desktopHosts, ...headlessHosts]).size).toBe(3);

        // A prune in one home leaves the other's aliases.
        yield* desktop.prune;
        expect((yield* headless.status).aliases).toHaveLength(1);
      }),
    ),
  );

  it.effect("updates an earlier build's block in place, still first", () =>
    withHome((home) =>
      Effect.gen(function* () {
        const earlier = [
          MeshSsh.MESH_SSH_INCLUDE_MARKER,
          "Host noli-*",
          `    Include "${home}/.ssh/noli/config"`,
          "Host *",
          "",
        ].join("\n");
        writeUserConfig(home, `${earlier}${USER_CONFIG}`);
        const ssh = yield* sshFor(home, newFixture());
        expect((yield* ssh.status).config).toBe("included");
        expect(yield* ssh.aliasFor(LAPTOP)).toBe("noli-laptop");
        expect(read(home, "config")).toBe(`${includeBlock(home)}${USER_CONFIG}`);
      }),
    ),
  );

  // What each file becomes once the user agrees; `block` is the text Noli keeps first.
  const displaced: ReadonlyArray<{
    readonly name: string;
    readonly folder?: string;
    readonly before: (block: string) => string;
    readonly after: (block: string) => string;
  }> = [
    {
      name: "below another tool's Include",
      before: (block) => `# Ajouté par un outil\nInclude ~/.tool/config\n\n${block}${USER_CONFIG}`,
      after: (block) =>
        `${block}# Ajouté par un outil\nInclude ~/.tool/config\n\nHost *\n${USER_CONFIG}`,
    },
    {
      name: "at the end, with no final newline",
      before: (block) => `Host=work\n  Port 2200\n${block.trimEnd()}`,
      after: (block) => `${block}Host=work\n  Port 2200\nHost *`,
    },
    {
      name: "from an earlier build, in a home with a non-ASCII name",
      folder: "josé",
      before: (block) => `User bob\n${block.replace("/*/hosts.conf", "/config")}Port 2200\n`,
      after: (block) => `${block}User bob\nHost *\nPort 2200\n`,
    },
    {
      name: "with the user's own path on its Include line",
      before: (block) => block.replace('hosts.conf"', 'hosts.conf" ~/.ssh/work'),
      after: (block) => `${block}${block.replace('hosts.conf"', 'hosts.conf" ~/.ssh/work')}`,
    },
    {
      name: "saved with CRLF line endings",
      before: (block) => block.replaceAll("\n", "\r\n"),
      after: (block) => `${block}${block.replaceAll("\n", "\r\n")}`,
    },
  ];
  it.effect.each(displaced)(
    "asks before it puts its block first again: $name",
    ({ folder, before, after }) =>
      withHome((root) =>
        Effect.gen(function* () {
          const home = folder === undefined ? root : NodePath.join(root, folder);
          const moved = before(includeBlock(home));
          writeUserConfig(home, moved);
          const ssh = yield* sshFor(home, newFixture());
          expect((yield* ssh.status).config).toBe("moved");
          expect((yield* ssh.aliasFor(BUILD_BOX).pipe(Effect.flip)).reason).toBe(
            "ssh_config_consent",
          );
          expect(read(home, "config")).toBe(moved);

          expect((yield* ssh.refresh).config).toBe("included");
          expect(read(home, "config")).toBe(after(includeBlock(home)));
          expect(yield* ssh.aliasFor(BUILD_BOX)).toBe("noli-build-box");

          // Displaced again: a background write leaves it there, and exact copies never pile up.
          const again = `Include ~/.tool/config\n${read(home, "config")}`;
          NodeFS.writeFileSync(sshPath(home, "config"), again);
          yield* ssh.rewrite;
          yield* ssh.prune;
          expect(read(home, "config")).toBe(again);
          yield* ssh.refresh;
          expect(read(home, "config").startsWith(includeBlock(home))).toBe(true);
          expect(read(home, "config").split(MeshSsh.MESH_SSH_INCLUDE_MARKER)).toHaveLength(
            after(includeBlock(home)).split(MeshSsh.MESH_SSH_INCLUDE_MARKER).length,
          );
        }),
      ),
  );

  it.effect.skipIf(!HAS_SSH)("keeps what the user's lines mean when it moves its block", () =>
    withHome((home) =>
      Effect.gen(function* () {
        // Not UTF-8: the user's bytes must survive as they are.
        const comment = Buffer.from("# caf\xe9\n", "latin1");
        writeUserConfig(
          home,
          Buffer.concat([
            comment,
            Buffer.from(
              `  host work\n  User bob\n${includeBlock(home)}ServerAliveInterval 7\nHost *\n  User carol\n`,
            ),
          ]),
        );
        const ssh = yield* sshFor(home, newFixture());
        const hosts = ["work", "elsewhere"];
        const earlier = hosts.map((host) => sshG(home, host));
        yield* ssh.refresh;
        expect(NodeFS.readFileSync(sshPath(home, "config")).includes(comment)).toBe(true);
        expect(hosts.map((host) => sshG(home, host))).toEqual(earlier);
        expect(earlier.map((options) => options.get("serveraliveinterval"))).toEqual(["7", "7"]);
        expect(sshG(home, "noli-build-box").get("user")).toBe("noli");
      }),
    ),
  );

  it.effect("leaves a linked ~/.ssh/config alone, and uses it once it has the block", () =>
    withHome((home) =>
      Effect.gen(function* () {
        const target = NodePath.join(home, "dotfiles-ssh-config");
        NodeFS.mkdirSync(sshPath(home), { mode: 0o700 });
        NodeFS.writeFileSync(target, USER_CONFIG);
        NodeFS.symlinkSync(target, sshPath(home, "config"));
        const ssh = yield* sshFor(home, newFixture());

        expect((yield* ssh.status).config).toBe("linked");
        const refused = yield* ssh.refresh.pipe(Effect.flip);
        expect(refused.detail).toContain("is a link");
        expect(NodeFS.readFileSync(target, "utf8")).toBe(USER_CONFIG);

        // A link stays a link even when it has the block, but not first.
        NodeFS.writeFileSync(target, `User bob\n${includeBlock(home)}`);
        expect((yield* ssh.status).config).toBe("linked");
        expect((yield* ssh.aliasFor(BUILD_BOX).pipe(Effect.flip)).reason).toBe("rejected");

        // The user pasted the lines into their own file.
        NodeFS.writeFileSync(target, `${includeBlock(home)}${USER_CONFIG}`);
        expect((yield* ssh.status).config).toBe("included");
        expect(yield* ssh.aliasFor(BUILD_BOX)).toBe("noli-build-box");
        expect(NodeFS.lstatSync(sshPath(home, "config")).isSymbolicLink()).toBe(true);
      }),
    ),
  );

  it.effect("refuses a hard-linked config and linked managed files", () =>
    withHome((home) =>
      Effect.gen(function* () {
        writeUserConfig(home);
        NodeFS.linkSync(sshPath(home, "config"), NodePath.join(home, "config-copy"));
        const ssh = yield* sshFor(home, newFixture());
        const hardLinked = yield* ssh.refresh.pipe(Effect.flip);
        expect(hardLinked.detail).toContain("another hard link");
        expect(read(home, "config")).toBe(USER_CONFIG);

        NodeFS.rmSync(NodePath.join(home, "config-copy"));
        yield* ssh.refresh;
        const [folder] = homeFolders(home);
        const hostsFile = sshPath(home, "noli", folder!, "hosts.conf");
        const elsewhere = NodePath.join(home, "elsewhere.conf");
        NodeFS.writeFileSync(elsewhere, "Host *\n");
        NodeFS.rmSync(hostsFile);
        NodeFS.symlinkSync(elsewhere, hostsFile);
        const linked = yield* ssh.refresh.pipe(Effect.flip);
        expect(linked.detail).toContain("is not a plain file");
        expect(NodeFS.readFileSync(elsewhere, "utf8")).toBe("Host *\n");
      }),
    ),
  );

  it.effect("refuses an ~/.ssh others can write to", () =>
    withHome((home) =>
      Effect.gen(function* () {
        writeUserConfig(home);
        NodeFS.chmodSync(sshPath(home), 0o777);
        const refused = yield* (yield* sshFor(home, newFixture())).refresh.pipe(Effect.flip);
        expect(refused.detail).toContain("others can write");
        expect(NodeFS.existsSync(sshPath(home, "noli"))).toBe(false);
      }),
    ),
  );

  it.effect("tells an older Windows helper without SSH apart, and drops its alias", () =>
    withHome((home) =>
      Effect.gen(function* () {
        writeUserConfig(home);
        const fixture = newFixture();
        const ssh = yield* sshFor(home, fixture);
        yield* ssh.refresh;
        fixture.keys.delete(LAPTOP);
        fixture.refusal = "the paired server's operating system does not support SSH";
        expect((yield* ssh.aliasFor(LAPTOP).pipe(Effect.flip)).reason).toBe("ssh_unsupported");
        expect((yield* ssh.status).aliases.map((alias) => alias.host)).toEqual(["noli-build-box"]);
        // Updated there: the same alias returns.
        fixture.keys.set(LAPTOP, hostKey(2));
        expect(yield* ssh.aliasFor(LAPTOP)).toBe("noli-laptop");
      }),
    ),
  );
});

// Windows OpenSSH's own rules, on files a POSIX system can hold: ssh.exe is not here to read them.
describe("MeshSsh on Windows", () => {
  const block = [
    MeshSsh.MESH_SSH_INCLUDE_MARKER,
    "Host noli-*",
    '    Include "~/.ssh/noli/*/hosts.conf"',
    "Host *",
    "",
  ];

  it.effect("writes aliases every OpenSSH there reads, in folders closed to other accounts", () =>
    withHome((home) =>
      Effect.gen(function* () {
        writeUserConfig(home, "Host work\n  Port 2200\n");
        const tools: Array<ReadonlyArray<string>> = [];
        const ssh = yield* sshFor(home, newFixture(), { windows: tools });
        expect((yield* ssh.aliasFor(BUILD_BOX).pipe(Effect.flip)).reason).toBe(
          "ssh_config_consent",
        );
        expect(yield* ssh.refresh).toMatchObject({
          supported: true,
          config: "included",
          includeLines: block.join("\n"),
          aliases: [{ host: "noli-build-box" }, { host: "noli-laptop" }],
        });
        expect(read(home, "config")).toBe(`${block.join("\n")}Host work\n  Port 2200\n`);

        const [folder] = homeFolders(home);
        expect(managed(home, "hosts.conf")).toContain(
          [
            "Host noli-build-box",
            "    IgnoreUnknown *",
            `    HostName noli-${BUILD_BOX}`,
            "    User noli",
            "    Port 22",
          ].join("\n"),
        );
        expect(managed(home, "hosts.conf")).toContain(
          `    UserKnownHostsFile "~/.ssh/noli/${folder}/known_hosts"\n`,
        );
        const secured = tools.filter((call) => call.includes("/inheritance:r"));
        expect(secured.map((call) => call[1])).toEqual([
          sshPath(home, "noli"),
          sshPath(home, "noli", folder!),
        ]);
        // Once a process: each write would otherwise start three more.
        yield* ssh.prune;
        expect(tools.filter((call) => call.includes("/inheritance:r"))).toHaveLength(2);
      }),
    ),
  );

  it.effect("starts the proxy without a shell, whichever way Noli runs", () =>
    withHome((home) =>
      Effect.gen(function* () {
        writeUserConfig(home);
        const shim = NodePath.join(home, "noli.cmd");
        NodeFS.writeFileSync(shim, "");
        const proxy = (options: Parameters<typeof sshFor>[2]) =>
          sshFor(home, newFixture(), {
            ...options,
            windows: [],
          }).pipe(
            Effect.flatMap((ssh) => ssh.refresh),
            Effect.map(() => /ProxyCommand (.*)/.exec(managed(home, "hosts.conf"))![1]),
          );
        const words = `"mesh" "ssh-proxy" "--control" "${WINDOWS_CONTROL}" "${BUILD_BOX}"`;
        expect(yield* proxy({})).toBe(`"${EXECUTABLE}" ${words}`);
        expect(yield* proxy({ environment: { NOLI_CLI_PATH: shim } })).toBe(`"${shim}" ${words}`);
        expect(
          yield* proxy({ entrypoint: "/app/bin.mjs", environment: { SystemRoot: "C:\\Windows" } }),
        ).toBe(
          `"C:\\Windows\\System32\\cmd.exe" /d /s /c "set ELECTRON_RUN_AS_NODE=1&& "${EXECUTABLE}" "/app/bin.mjs" ${words}"`,
        );
        // cmd.exe would expand it.
        const refused = yield* sshFor(home, newFixture(), {
          controlPath: "C:\\100%\\mesh.sock",
          windows: [],
        }).pipe(
          Effect.flatMap((ssh) => ssh.refresh),
          Effect.flip,
        );
        expect(refused.detail).toContain("characters an SSH configuration cannot hold");
      }),
    ),
  );

  it.effect(
    "keeps a CRLF file CRLF, and its block recognised whichever way an editor saves it",
    () =>
      withHome((home) =>
        Effect.gen(function* () {
          const own = "Host work\r\n  Port 2200\r\n";
          writeUserConfig(home, `\ufeff${own}`);
          const ssh = yield* sshFor(home, newFixture(), { windows: [] });
          yield* ssh.refresh;
          // A byte order mark is only skipped at the start of the file, so it cannot stay behind it.
          expect(read(home, "config")).toBe(`${block.join("\r\n")}${own}`);
          expect((yield* ssh.status).config).toBe("included");
          writeUserConfig(home, read(home, "config").replaceAll("\r\n", "\n"));
          expect((yield* ssh.status).config).toBe("included");

          // Below other lines it is Noli's own in either form: moved, never copied.
          writeUserConfig(home, `User bob\r\n${block.join("\r\n")}${own}`);
          expect((yield* ssh.status).config).toBe("moved");
          yield* ssh.refresh;
          expect(read(home, "config")).toBe(`${block.join("\r\n")}User bob\r\nHost *\r\n${own}`);
        }),
      ),
  );

  it.effect.skipIf(!HAS_SSH)("writes hosts OpenSSH accepts", () =>
    withHome((home) =>
      Effect.gen(function* () {
        writeUserConfig(home);
        yield* (yield* sshFor(home, newFixture(), { windows: [] })).refresh;
        const [folder] = homeFolders(home);
        const parsed = NodeChildProcess.execFileSync(
          "/usr/bin/ssh",
          ["-G", "-F", sshPath(home, "noli", folder!, "hosts.conf"), "noli-build-box"],
          { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
        );
        expect(parsed).toContain(`hostkeyalias noli-${BUILD_BOX}\n`);
        expect(parsed).toContain(`proxycommand "${EXECUTABLE}" "mesh" "ssh-proxy"`);
      }),
    ),
  );
});
