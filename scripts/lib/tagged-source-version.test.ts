// oxlint-disable effecttsgo/node-builtin-import -- Exercises Git tag discovery against temporary repositories.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import { expect, it } from "vite-plus/test";

import { releasePackageFiles, resolveTaggedSourceVersion } from "./tagged-source-version.ts";

function makeRoot() {
  const root = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "tagged-source-version-"));
  return {
    root,
    writeManifest: (relativePath: string, version: string) => {
      const filePath = NodePath.join(root, relativePath);
      NodeFS.mkdirSync(NodePath.dirname(filePath), { recursive: true });
      NodeFS.writeFileSync(filePath, JSON.stringify({ version }));
    },
    git: (...args: ReadonlyArray<string>) =>
      NodeChildProcess.execFileSync(
        "git",
        ["-c", "user.name=Test", "-c", "user.email=test@example.com", ...args],
        { cwd: root, stdio: "pipe" },
      ),
    [Symbol.dispose]: () => NodeFS.rmSync(root, { recursive: true, force: true }),
  };
}

it("reports the manifest version even when HEAD carries an upstream release tag", () => {
  using repo = makeRoot();
  for (const relativePath of releasePackageFiles) repo.writeManifest(relativePath, "0.2.0");
  repo.git("init", "--quiet");
  repo.git("add", ".");
  repo.git("commit", "--quiet", "--no-gpg-sign", "-m", "source");
  repo.git("tag", "--no-sign", "-a", "v0.1.16", "-m", "upstream release");
  repo.git("tag", "--no-sign", "v0.1.17-nightly.20261031.3977");

  expect(resolveTaggedSourceVersion(repo.root, "0.2.0", {})).toBe("0.2.0");
});

it("takes the release job's NOLI_RELEASE_VERSION over the manifest", () => {
  expect(resolveTaggedSourceVersion("/unused", "0.2.0", { NOLI_RELEASE_VERSION: "0.2.1" })).toBe(
    "0.2.1",
  );
  expect(
    resolveTaggedSourceVersion("/unused", "0.2.0", { NOLI_RELEASE_VERSION: " 0.3.0-rc.1\n" }),
  ).toBe("0.3.0-rc.1");
  expect(resolveTaggedSourceVersion("/unused", "0.2.0", { NOLI_RELEASE_VERSION: "  " })).toBe(
    "0.2.0",
  );
});
