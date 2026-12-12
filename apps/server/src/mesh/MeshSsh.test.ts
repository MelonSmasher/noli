// oxlint-disable effecttsgo/node-builtin-import -- the tests stage real SSH config files in a temp home.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as MeshControl from "./MeshControl.ts";
import * as MeshControlTestkit from "./MeshControl.testkit.ts";
import * as MeshPaths from "./MeshPaths.ts";
import * as MeshSsh from "./MeshSsh.ts";
import { parseSshProxyArgs, sshProxyArgs } from "./sshProxy.ts";

const BUILD_BOX = "a".repeat(64);
const LAPTOP = "b".repeat(64);
const CHAT_ONLY = "c".repeat(64);
// Quotes and percent signs must survive both OpenSSH's token expansion and the shell.
const CONTROL = "/run/user/1000/noli mesh/it's%h.sock";
const EXECUTABLE = "/opt/Noli/noli";

const hostKey = (byte: number) =>
  `ssh-ed25519 ${Buffer.concat([
    Buffer.from("\0\0\0\x0bssh-ed25519\0\0\0\x20", "latin1"),
    Buffer.alloc(32, byte),
  ]).toString("base64")}`;

interface Fixture {
  servers: Array<{ instance_id: string; peer_id: string; name: string }>;
  keys: Map<string, string>;
}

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

/** A temporary home, never the real `~/.ssh`, and a helper that serves `fixture`. */
const withSsh = <A, E>(
  use: (input: {
    readonly ssh: MeshSsh.MeshSsh["Service"];
    readonly fixture: Fixture;
    readonly home: string;
  }) => Effect.Effect<A, E>,
  prepare: (home: string) => void = () => {},
) =>
  Effect.acquireRelease(
    Effect.sync(() => NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-mesh-ssh-"))),
    (directory) => Effect.sync(() => NodeFS.rmSync(directory, { recursive: true, force: true })),
  ).pipe(
    Effect.flatMap((home) => {
      prepare(home);
      const fixture: Fixture = {
        servers: [
          { instance_id: BUILD_BOX, peer_id: "p1", name: "Build Box" },
          { instance_id: LAPTOP, peer_id: "p2", name: "laptop" },
          { instance_id: CHAT_ONLY, peer_id: "p3", name: "Phone relay" },
        ],
        keys: new Map([
          [BUILD_BOX, hostKey(1)],
          [LAPTOP, hostKey(2)],
        ]),
      };
      const layer = MeshSsh.layer.pipe(
        Layer.provide(
          Layer.mergeAll(
            MeshControlTestkit.layer(
              Effect.sync(() => helperStatus(fixture)),
              {
                sshInfo: (instanceId) => {
                  const key = fixture.keys.get(instanceId);
                  return key === undefined
                    ? Effect.fail(
                        MeshControl.helperRefusal(
                          "the paired server does not allow SSH for this device",
                        ),
                      )
                    : Effect.succeed(key);
                },
              },
            ),
            Layer.succeed(
              MeshPaths.MeshPaths,
              MeshPaths.MeshPaths.of({ stateDir: home, controlPath: CONTROL, ingressPath: "" }),
            ),
            Layer.succeed(HostProcess.HomeDirectory, home),
            Layer.succeed(HostProcess.Platform, "linux"),
            Layer.succeed(HostProcess.ExecutablePath, EXECUTABLE),
            Layer.succeed(HostProcess.IsExecutable, true),
            NodeServices.layer,
          ),
        ),
      );
      return MeshSsh.MeshSsh.pipe(
        Effect.flatMap((ssh) => use({ ssh, fixture, home })),
        Effect.provide(layer),
      );
    }),
    Effect.scoped,
  );

const read = (home: string, file: string) =>
  NodeFS.readFileSync(NodePath.join(home, ".ssh", file), "utf8");

const USER_CONFIG = [
  "# my own config\r",
  "User original",
  "Host ordinary",
  "  Port 2202",
  "Host *",
  "  StrictHostKeyChecking no",
  "# no trailing newline",
].join("\n");

const writeUserConfig = (home: string) => {
  NodeFS.mkdirSync(NodePath.join(home, ".ssh"), { mode: 0o700 });
  NodeFS.writeFileSync(NodePath.join(home, ".ssh", "config"), USER_CONFIG, { mode: 0o644 });
};

describe("MeshSsh", () => {
  it.effect("writes an alias for each paired server and the Include once, leaving the rest", () =>
    withSsh(
      ({ ssh, home }) =>
        Effect.gen(function* () {
          const status = yield* ssh.refresh;
          // The chat-only server serves no SSH, so it gets no alias.
          expect(status).toEqual({
            supported: true,
            included: true,
            aliases: [
              { instanceId: BUILD_BOX, host: "noli-build-box" },
              { instanceId: LAPTOP, host: "noli-laptop" },
            ],
          });

          const include = [
            MeshSsh.MESH_SSH_INCLUDE_MARKER,
            "Host noli-*",
            `    Include "${home}/.ssh/noli/config"`,
            "Host *",
            "",
          ].join("\n");
          expect(read(home, "config")).toBe(`${include}${USER_CONFIG}`);
          expect(NodeFS.statSync(NodePath.join(home, ".ssh", "config")).mode & 0o777).toBe(0o644);

          const aliases = read(home, "noli/config");
          expect(aliases).toContain(
            [
              "Host noli-build-box",
              "    User noli",
              `    ProxyCommand /usr/bin/env ELECTRON_RUN_AS_NODE=1 '${EXECUTABLE}' 'mesh' 'ssh-proxy' '--control' '/run/user/1000/noli mesh/it'\\''s%%h.sock' '${BUILD_BOX}'`,
              "    ProxyJump none",
              `    HostKeyAlias noli-${BUILD_BOX}`,
              "    HostKeyAlgorithms ssh-ed25519",
              "    StrictHostKeyChecking yes",
              `    UserKnownHostsFile "${home}/.ssh/noli/known_hosts"`,
              "    GlobalKnownHostsFile /dev/null",
            ].join("\n"),
          );
          expect(aliases).toContain("Host noli-laptop\n");
          expect(aliases).not.toContain(CHAT_ONLY);
          expect(read(home, "noli/known_hosts")).toBe(
            `noli-${BUILD_BOX} ${hostKey(1)}\nnoli-${LAPTOP} ${hostKey(2)}\n`,
          );

          // Idempotent: a second refresh changes nothing and adds no second Include.
          yield* ssh.refresh;
          expect(read(home, "config")).toBe(`${include}${USER_CONFIG}`);
          expect(read(home, "noli/config")).toBe(aliases);
        }),
      writeUserConfig,
    ),
  );

  it.effect("removes a server's alias and pin when its pairing goes", () =>
    withSsh(
      ({ ssh, fixture, home }) =>
        Effect.gen(function* () {
          yield* ssh.refresh;
          const userConfig = read(home, "config");

          fixture.servers = fixture.servers.filter((server) => server.instance_id !== BUILD_BOX);
          yield* ssh.prune;

          expect(read(home, "noli/config")).not.toContain("noli-build-box");
          expect(read(home, "noli/config")).toContain("Host noli-laptop\n");
          expect(read(home, "noli/known_hosts")).toBe(`noli-${LAPTOP} ${hostKey(2)}\n`);
          expect(read(home, "config")).toBe(userConfig);
          expect((yield* ssh.status).aliases.map((alias) => alias.host)).toEqual(["noli-laptop"]);
        }),
      writeUserConfig,
    ),
  );

  it.effect("never re-pins a host key that changed, and keeps chat-only apart from pairing", () =>
    withSsh(({ ssh, fixture, home }) =>
      Effect.gen(function* () {
        expect(yield* ssh.aliasFor(BUILD_BOX)).toBe("noli-build-box");
        fixture.keys.set(BUILD_BOX, hostKey(9));
        const changed = yield* ssh.aliasFor(BUILD_BOX).pipe(Effect.flip);
        expect(changed.detail).toContain("host key changed");
        expect(read(home, "noli/known_hosts")).toBe(`noli-${BUILD_BOX} ${hostKey(1)}\n`);

        const chatOnly = yield* ssh.aliasFor(CHAT_ONLY).pipe(Effect.flip);
        expect(chatOnly.reason).toBe("chat_only");
      }),
    ),
  );

  it.effect("leaves a linked ~/.ssh/config alone", () =>
    withSsh(
      ({ ssh, home }) =>
        Effect.gen(function* () {
          const refused = yield* ssh.refresh.pipe(Effect.flip);
          expect(refused.detail).toContain("is a link");
          expect(NodeFS.readFileSync(NodePath.join(home, "dotfiles-ssh-config"), "utf8")).toBe(
            USER_CONFIG,
          );
        }),
      (home) => {
        NodeFS.mkdirSync(NodePath.join(home, ".ssh"), { mode: 0o700 });
        NodeFS.writeFileSync(NodePath.join(home, "dotfiles-ssh-config"), USER_CONFIG);
        NodeFS.symlinkSync(
          NodePath.join(home, "dotfiles-ssh-config"),
          NodePath.join(home, ".ssh", "config"),
        );
      },
    ),
  );
});

describe("mesh ssh-proxy", () => {
  it("takes back exactly the arguments an alias's ProxyCommand passes", () => {
    const [mesh, command, ...rest] = sshProxyArgs(CONTROL, BUILD_BOX);
    expect([mesh, command]).toEqual(["mesh", "ssh-proxy"]);
    expect(parseSshProxyArgs(rest)).toEqual({ controlPath: CONTROL, instanceId: BUILD_BOX });
    expect(parseSshProxyArgs(["--control", "relative.sock", BUILD_BOX])).toBeUndefined();
    expect(parseSshProxyArgs(["--control", CONTROL, "build-box.example"])).toBeUndefined();
    expect(parseSshProxyArgs(["--control", CONTROL, BUILD_BOX, "-v"])).toBeUndefined();
  });
});
