// oxlint-disable effecttsgo/node-builtin-import -- Runs the real POSIX installer against a temporary HOME.
import * as HostProcess from "@noli/shared/HostProcess";
import * as NodeChildProcess from "node:child_process";
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import { describe, expect, it } from "vite-plus/test";

const installer = NodePath.join(import.meta.dirname, "install.sh");

/** An extracted archive whose `noli` only reports its version. */
async function makePackage(root: string, version: string) {
  const dir = NodePath.join(root, `noli-${version}`);
  await NodeFSP.mkdir(dir);
  await NodeFSP.writeFile(NodePath.join(dir, "noli"), `#!/bin/sh\necho "noli v${version}"\n`, {
    mode: 0o755,
  });
  await NodeFSP.copyFile(installer, NodePath.join(dir, "install.sh"));
  return dir;
}

function install(packageDir: string, home: string) {
  return NodeChildProcess.spawnSync("/bin/sh", [NodePath.join(packageDir, "install.sh")], {
    env: { PATH: "/usr/bin:/bin", HOME: home, NOLI_INSTALL_SKIP_SERVICE: "1" },
    encoding: "utf8",
  });
}

describe.skipIf(HostProcess.Platform.defaultValue() === "win32")("headless install.sh", () => {
  it("switches current, keeps one previous version and leaves unrelated folders alone", async () => {
    const root = await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "noli-install-"));
    try {
      const home = NodePath.join(root, "home");
      const lib = NodePath.join(home, ".local/lib/noli");
      await NodeFSP.mkdir(NodePath.join(lib, "0.9-user"), { recursive: true });
      for (const version of ["1.0.0", "1.1.0", "1.2.0"]) {
        expect(install(await makePackage(root, version), home).status).toBe(0);
      }

      expect(await NodeFSP.readlink(NodePath.join(lib, "current"))).toBe("1.2.0");
      expect(await NodeFSP.readlink(NodePath.join(home, ".local/bin/noli"))).toBe(
        "../lib/noli/current/noli",
      );
      expect((await NodeFSP.readdir(lib)).toSorted()).toEqual([
        "0.9-user",
        "1.1.0",
        "1.2.0",
        "current",
      ]);
      const run = NodeChildProcess.spawnSync(NodePath.join(home, ".local/bin/noli"), {
        encoding: "utf8",
      });
      expect(run.stdout.trim()).toBe("noli v1.2.0");
    } finally {
      await NodeFSP.rm(root, { recursive: true, force: true });
    }
  });

  it("refuses to replace a bin entry or current link it did not write", async () => {
    const root = await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "noli-install-"));
    try {
      const home = NodePath.join(root, "home");
      const bin = NodePath.join(home, ".local/bin/noli");
      const current = NodePath.join(home, ".local/lib/noli/current");
      const pkg = await makePackage(root, "1.0.0");
      await NodeFSP.mkdir(NodePath.dirname(bin), { recursive: true });
      await NodeFSP.mkdir(NodePath.dirname(current), { recursive: true });

      for (const [path, make] of [
        [bin, () => NodeFSP.writeFile(bin, "mine")],
        [bin, () => NodeFSP.symlink("/usr/bin/true", bin)],
        [current, () => NodeFSP.symlink("/etc", current)],
      ] as const) {
        await make();
        const result = install(pkg, home);
        expect(result.status).toBe(1);
        expect(result.stderr).toContain(`Refusing to replace unrelated`);
        await NodeFSP.rm(path);
      }
      expect(await NodeFSP.readdir(NodePath.dirname(current))).toEqual([]);
    } finally {
      await NodeFSP.rm(root, { recursive: true, force: true });
    }
  });
});
