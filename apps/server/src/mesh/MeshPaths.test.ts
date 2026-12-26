import { afterEach, assert, it } from "@effect/vitest";

import { contextIngressPath, deriveMeshPaths } from "./MeshPaths.ts";

const originalTmpdir = process.env.TMPDIR;
afterEach(() => {
  if (originalTmpdir === undefined) delete process.env.TMPDIR;
  else process.env.TMPDIR = originalTmpdir;
});

it("keeps the sockets under /tmp when every other directory is too long for a socket address", () => {
  // macOS: no runtime dir, and the per-user temporary directory is a long /var/folders path.
  process.env.TMPDIR = `/var/folders/jn/h2s6tv791h76hrvb66f711gm0000gn/T/noli-cli-smoke-gRAw25`;
  const paths = deriveMeshPaths({
    platform: "linux",
    stateDir: "/Users/someone/.noli/userdata",
    runtimeDir: undefined,
  });
  assert.match(paths.ingressPath, /^\/tmp\/noli-mesh-[0-9a-f]{16}\/mesh-ingress\.sock$/);
  assert.isAtMost(Buffer.byteLength(paths.ingressPath), 100);
});

it("sizes the socket directory for the context socket, the longest beside the ingress", () => {
  // The ingress alone would fit here (96 bytes); its `.context` sibling would not (104).
  process.env.TMPDIR = `/${"t".repeat(49)}`;
  const paths = deriveMeshPaths({
    platform: "linux",
    stateDir: "/home/someone/.noli/userdata",
    runtimeDir: undefined,
  });
  assert.match(paths.ingressPath, /^\/tmp\/noli-mesh-[0-9a-f]{16}\/mesh-ingress\.sock$/);
  assert.isAtMost(Buffer.byteLength(contextIngressPath(paths.ingressPath)), 100);
});

it("prefers the runtime directory when the socket path fits", () => {
  const paths = deriveMeshPaths({
    platform: "linux",
    stateDir: "/home/someone/.noli/userdata",
    runtimeDir: "/run/user/1000",
  });
  assert.match(paths.controlPath, /^\/run\/user\/1000\/noli-mesh-[0-9a-f]{16}\/mesh\.sock$/);
});

it("keeps the endpoints in the home on Windows, apart from the helper's state", () => {
  const stateDir = `/home/${"n".repeat(120)}/userdata`;
  const paths = deriveMeshPaths({ platform: "win32", stateDir, runtimeDir: "/run/user/1000" });
  assert.strictEqual(paths.stateDir, `${stateDir}/mesh`);
  assert.strictEqual(paths.controlPath, `${stateDir}/mesh-ipc/mesh.sock`);
  assert.strictEqual(paths.ingressPath, `${stateDir}/mesh-ipc/mesh-ingress.sock`);
});
