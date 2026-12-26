// oxlint-disable effecttsgo/node-builtin-import -- Reads the packaging files and stages a fake archive on disk.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { afterEach, describe, expect, it } from "@effect/vitest";

import { README, debName, renderControl, stageDebRoot } from "./package-deb.ts";
import {
  APP_ID,
  RUNTIME_BRANCH,
  flatpakBundleName,
  renderMetadata,
  renderMetainfo,
} from "./package-flatpak.ts";

const PACKAGING = NodePath.join(import.meta.dirname, "..", "packaging", "flatpak");
const read = (name: string) => NodeFS.readFileSync(NodePath.join(PACKAGING, name), "utf8");

const dirs: string[] = [];
afterEach(() => {
  for (const dir of dirs.splice(0)) NodeFS.rmSync(dir, { recursive: true, force: true });
});
const tempDir = () => {
  const dir = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-linux-packages-"));
  dirs.push(dir);
  return dir;
};

describe("package-flatpak", () => {
  it("names the bundle and runs the Electron app on the runtime zypak was built for", () => {
    for (const arch of ["x86_64", "aarch64"] as const) {
      expect(flatpakBundleName("1.2.3", arch)).toBe(`Noli_1.2.3_${arch}.flatpak`);
      expect(renderMetadata(arch)).toBe(
        [
          "[Application]",
          `name=${APP_ID}`,
          `runtime=org.freedesktop.Platform/${arch}/${RUNTIME_BRANCH}`,
          `sdk=org.freedesktop.Sdk/${arch}/${RUNTIME_BRANCH}`,
          "command=noli-desktop",
          "",
        ].join("\n"),
      );
    }
    expect(read("noli-desktop")).toContain("exec zypak-wrapper /app/noli/noli");
  });

  it("fills the release into the metainfo, which says the app is not a sandbox", () => {
    const metainfo = renderMetainfo(read(`${APP_ID}.metainfo.xml`), "1.2.3", "2026-12-13");
    expect(metainfo).toContain('<release version="1.2.3" date="2026-12-13"/>');
    expect(metainfo).toContain(`<id>${APP_ID}</id>`);
    expect(metainfo).toContain(`<launchable type="desktop-id">${APP_ID}.desktop</launchable>`);
    expect(metainfo).toContain("not a security sandbox");
    expect(metainfo).not.toContain("@");
    expect(() => renderMetainfo(metainfo, "1.2", "2026-12-13")).toThrow("Unexpected version");
    expect(() => renderMetainfo(metainfo, "1.2.3", "today")).toThrow("Unexpected date");
  });

  it("registers the noli:// handler under the app id", () => {
    const desktop = read(`${APP_ID}.desktop`).split("\n");
    expect(desktop).toContain("Exec=noli-desktop %U");
    expect(desktop).toContain(`Icon=${APP_ID}`);
    expect(desktop).toContain(`StartupWMClass=${APP_ID}`);
    expect(desktop).toContain("MimeType=x-scheme-handler/noli;");
  });

  it("grants what running the server on the host and the keyring need", () => {
    const permissions = JSON.parse(read("permissions.json")) as string[];
    expect(permissions).toEqual(
      expect.arrayContaining([
        "--filesystem=host",
        "--filesystem=/tmp",
        "--share=network",
        "--talk-name=org.freedesktop.Flatpak",
        "--talk-name=org.freedesktop.secrets",
      ]),
    );
    expect(new Set(permissions).size).toBe(permissions.length);
  });
});

describe("desktop .deb scripts", () => {
  it("leave /usr/bin/noli to the noli-server package", () => {
    for (const name of ["after-install.tpl", "after-remove.tpl"]) {
      const script = NodeFS.readFileSync(NodePath.join(PACKAGING, "..", "deb", name), "utf8");
      expect(script).toMatch(/^#!\/bin\/bash\n/);
      expect(script).not.toMatch(/^[^#]*(update-alternatives|\/usr\/bin\/\$\{executable\})/m);
      expect(script).toContain("/etc/apparmor.d/${executable}");
    }
  });
});

describe("package-deb", () => {
  it("depends on what dpkg-shlibdeps found plus git, and starts nothing", () => {
    expect(debName("1.2.3", "arm64")).toBe("noli-server_1.2.3_arm64.deb");
    const control = renderControl({
      version: "1.2.3",
      depends: "libc6 (>= 2.34)",
      arch: "amd64",
    });
    expect(control.split("\n")).toEqual(
      expect.arrayContaining([
        "Package: noli-server",
        "Version: 1.2.3",
        "Architecture: amd64",
        "Depends: libc6 (>= 2.34), git, ca-certificates",
      ]),
    );
    expect(control.endsWith("\n")).toBe(true);
    expect(() => renderControl({ version: "v1", depends: "", arch: "amd64" })).toThrow(
      "Unexpected version",
    );
    expect(README).toContain("noli service restart");
  });

  it("puts the server in /usr/lib/noli without install.sh and links /usr/bin/noli", async () => {
    const work = tempDir();
    const tree = NodePath.join(work, "noli-1.2.3-linux-x64");
    NodeFS.mkdirSync(tree);
    for (const name of ["noli", "noli-mesh", "install.sh", "LICENSE"]) {
      NodeFS.writeFileSync(NodePath.join(tree, name), name);
    }
    const archive = NodePath.join(work, "noli-1.2.3-linux-x64.tar.gz");
    NodeChildProcess.execFileSync("tar", ["-czf", archive, "-C", work, "noli-1.2.3-linux-x64"]);

    const root = NodePath.join(work, "root");
    const lib = await stageDebRoot(archive, root);

    expect(lib).toBe(NodePath.join(root, "usr", "lib", "noli"));
    expect(NodeFS.readdirSync(lib).toSorted()).toEqual(["LICENSE", "noli", "noli-mesh"]);
    expect(NodeFS.readlinkSync(NodePath.join(root, "usr", "bin", "noli"))).toBe("../lib/noli/noli");
    const doc = NodePath.join(root, "usr", "share", "doc", "noli-server");
    expect(NodeFS.readFileSync(NodePath.join(doc, "copyright"), "utf8")).toBe("LICENSE");
    expect(NodeFS.readFileSync(NodePath.join(doc, "README"), "utf8")).toBe(README);
  });
});
