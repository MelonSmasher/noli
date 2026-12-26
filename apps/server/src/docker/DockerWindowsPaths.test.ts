// oxlint-disable effecttsgo/node-builtin-import -- the fake disk joins Windows paths on any host.
import { describe, expect, it } from "@effect/vitest";
import * as NodePath from "node:path";

import {
  resolveWindowsFolder,
  resolveWindowsFolders,
  windowsBind,
  windowsBindsAsChecked,
  windowsSource,
  type WindowsFiles,
} from "./DockerWindowsPaths.ts";

const { basename, dirname, join } = NodePath.win32;
const failure = (code: string) => Object.assign(new Error(code), { code });

/**
 * A Windows disk as this user sees it. `links` are junctions, short names and remapped drives; a
 * link to null leads somewhere this user can't open. Folders listed in `caseSensitive` hold
 * names that differ only in case.
 */
const disk = (input: {
  readonly folders: ReadonlyArray<string>;
  readonly links?: Readonly<Record<string, string | null>>;
  readonly caseSensitive?: ReadonlyArray<string>;
}): WindowsFiles => {
  const links = new Map(Object.entries(input.links ?? {}));
  const entries = [...input.folders, ...links.keys()];
  const find = (parent: string, name: string) => {
    const wanted = join(parent, name);
    const exact = entries.find((entry) => entry === wanted);
    if (exact !== undefined || input.caseSensitive?.includes(parent) === true) return exact;
    return entries.find((entry) => entry.toLowerCase() === wanted.toLowerCase());
  };
  const follow = (path: string, last: boolean): string => {
    const parent = dirname(path);
    const found =
      parent === path
        ? entries.find((entry) => entry.toLowerCase() === path.toLowerCase())
        : find(follow(parent, true), basename(path));
    if (found === undefined) throw failure("ENOENT");
    if (!last || !links.has(found)) return found;
    const target = links.get(found);
    if (target == null) throw failure("EACCES");
    return follow(target, true);
  };
  return {
    realpath: async (path) => follow(path, true),
    lstat: async (path) => {
      const found = follow(path, false);
      return { isDirectory: () => !links.has(found) };
    },
  };
};

describe("windowsSource", () => {
  it.each([
    ["C:\\work\\app", "C:\\work\\app"],
    ["c:/work/app/", "C:\\work\\app"],
    ["C:\\work/app\\.\\src\\..", "C:\\work\\app"],
    ["C:\\work\\..\\..\\..\\Windows", "C:\\Windows"],
    ["\\\\?\\C:\\work\\app", "C:\\work\\app"],
    ["d:\\", "D:\\"],
    ["/c/work/app", "C:\\work\\app"],
    ["//c/work/app", "C:\\work\\app"],
    ["/c", "C:\\"],
    ["/mnt/c/work", "C:\\work"],
    ["/host_mnt/c/work", "C:\\work"],
    ["/run/desktop/mnt/host/c/work", "C:\\work"],
    ["/run/desktop/mnt/host/c/work/../../Windows", "C:\\Windows"],
  ])("%s is the folder %s", (source, path) => {
    expect(windowsSource(source)).toEqual({ kind: "folder", path });
  });

  it.each([
    "\\\\.\\pipe\\docker_engine",
    "//./pipe/docker_engine",
    "\\\\.\\PIPE\\dockerDesktopLinuxEngine",
    "\\\\?\\pipe\\docker_engine",
    "\\/.\\pipe/anything",
    "/var/run/docker.sock",
    "/run/docker.sock",
    "//var//run//docker.sock",
    "/run/host-services/docker.proxy.sock",
    "/run/containerd/containerd.sock",
  ])("%s is the engine", (source) => {
    expect(windowsSource(source)).toEqual({ kind: "engine" });
  });

  it.each([
    // Other ways to a pipe or a device.
    "\\\\localhost\\pipe\\docker_engine",
    "\\\\127.0.0.1\\pipe\\docker_engine",
    "\\\\?\\GLOBALROOT\\Device\\NamedPipe\\docker_engine",
    "\\\\?\\UNC\\localhost\\pipe\\docker_engine",
    "\\\\.\\C:\\work",
    "//?/C:/work",
    "\\??\\C:\\work",
    "\\\\?\\Volume{b75e2c83-0000-0000-0000-602f00000000}\\work",
    // Shares, WSL's disks among them.
    "\\\\server\\share",
    "\\\\wsl.localhost\\Ubuntu\\home\\me",
    // Inside Docker Desktop's own machine, where a path can lead back to its socket.
    "/",
    "/etc",
    "/proc/1/root/run/docker.sock",
    "/run/desktop/mnt/host/wsl/docker-desktop-bind-mounts",
    "/var/lib/docker",
    // Not a full path, or not the one Windows would open.
    "work",
    "C:work",
    "C:",
    "\\work",
    "%USERPROFILE%",
    "C:\\work\\app.",
    "C:\\work\\app ",
    "C:\\work\\.. \\Windows",
    "C:\\work\\...\\Windows",
    "C:\\work\\app:stream",
    "C:\\work\\app::$INDEX_ALLOCATION",
    "C:\\work\\nul",
    "C:\\work\\COM1.txt",
    "C:\\work\\com¹",
    "C:\\work\\a?p",
    "C:\\work\\a\u0000p",
    "\\\\?\\C:\\work\\..\\Windows",
    "\\\\?\\C:\\work/app",
    "",
  ])("%j can't be checked", (source) => {
    expect(windowsSource(source).kind).toBe("unchecked");
  });
});

describe("windowsBind", () => {
  it.each([
    ["C:\\work:/app", "C:\\work", ":/app", false],
    ["c:/work:C:\\app:ro", "c:/work", ":C:\\app:ro", false],
    ["\\\\?\\C:\\work:D:", "\\\\?\\C:\\work", ":D:", false],
    ["/c/work:/app:rw,z", "/c/work", ":/app:rw,z", false],
    ["data:/var/lib/data", "data", ":/var/lib/data", true],
    ["data:C:\\data:ro", "data", ":C:\\data:ro", true],
  ])("%s", (spec, source, rest, volume) => {
    expect(windowsBind(spec)).toEqual({ source, rest, volume });
  });

  // A folder to one daemon and a volume to the other, or parts left over that one might read.
  it.each([
    "x:/data",
    "x:/data:ro",
    "C:\\work",
    "C:\\work:ro",
    "C:\\work:/app:ro:/etc",
    "C:\\work:/app:/etc",
    "\\\\.\\C:\\work:/app",
    "\\\\.\\pipe\\docker_engine:\\\\.\\pipe\\docker_engine",
    "./work:/app",
    "..:/app",
    ":/app",
    "data:app",
    "",
  ])("%j reads as more than one thing", (spec) => {
    expect(windowsBind(spec)).toBeNull();
  });
});

describe("resolveWindowsFolder", () => {
  const folders = ["C:\\", "C:\\work", "C:\\work\\app", "C:\\Users", "C:\\Users\\Other", "D:\\"];

  it.each([
    ["as the disk spells it", "C:\\WORK\\App", "C:\\work\\app", {}],
    ["one not made yet", "C:\\work\\app\\data\\db", "C:\\work\\app\\data\\db", {}],
    [
      "through a junction",
      "C:\\work\\app\\out\\x",
      "C:\\Users\\Other\\x",
      { "C:\\work\\app\\out": "C:\\Users\\Other" },
    ],
    ["through a short name", "C:\\OTHERS~1", "C:\\Users", { "C:\\OTHERS~1": "C:\\Users" }],
    [
      "through a drive that stands for a folder",
      "P:\\app",
      "C:\\work\\app",
      { "P:\\": "C:\\work" },
    ],
  ] as const)("%s", async (_name, path, expected, links) => {
    expect(await resolveWindowsFolder(path, disk({ folders, links }))).toBe(expected);
  });

  it("follows no link it can't see the end of, since Docker may", async () => {
    const links = {
      "C:\\work\\app\\secret": null,
      "C:\\work\\app\\gone": "C:\\nowhere",
    };
    const files = disk({ folders, links });
    expect(await resolveWindowsFolder("C:\\work\\app\\secret", files)).toBeNull();
    expect(await resolveWindowsFolder("C:\\work\\app\\secret\\x", files)).toBeNull();
    expect(await resolveWindowsFolder("C:\\work\\app\\gone", files)).toBeNull();
    expect(await resolveWindowsFolder("C:\\work\\app\\gone\\x", files)).toBeNull();
    expect(await resolveWindowsFolder("Z:\\x", files)).toBeNull();
  });

  it("never trusts a real drive this user alone has remapped into the project", async () => {
    // `D:` leads into the project here, and to the real disk for Docker.
    const files = disk({
      folders: folders.filter((path) => path !== "D:\\"),
      links: { "D:\\": "C:\\work\\app", "C:\\work\\app\\way": "D:\\secret" },
    });
    // Docker is given the folder that was checked, on a drive that is what it says.
    expect(await resolveWindowsFolder("D:\\secret", files)).toBe("C:\\work\\app\\secret");
    const swapped = disk({ folders, links: { "D:\\": "C:\\work" } });
    const pretending: WindowsFiles = {
      ...swapped,
      realpath: async (path) =>
        path.toLowerCase() === "d:\\data" ? "D:\\data" : swapped.realpath(path),
    };
    expect(await resolveWindowsFolder("D:\\data", pretending)).toBeNull();
  });

  it("refuses a name whose lower case, which the daemon opens, is another folder", async () => {
    const files = disk({
      folders: [...folders, "C:\\work\\app\\Data"],
      links: { "C:\\work\\app\\data": "C:\\Users\\Other" },
      caseSensitive: ["C:\\work\\app"],
    });
    expect(await resolveWindowsFolder("C:\\work\\app\\Data", files)).toBeNull();
  });

  it("refuses what resolves onto a share", async () => {
    const files: WindowsFiles = {
      realpath: () => Promise.resolve("\\\\server\\share\\app"),
      lstat: () => Promise.reject(failure("ENOENT")),
    };
    expect(await resolveWindowsFolder("N:\\app", files)).toBeNull();
  });
});

describe("windowsBindsAsChecked", () => {
  it("gives Docker the folders that were checked, and leaves the rest as it was", async () => {
    const files = disk({
      folders: ["C:\\", "C:\\work", "C:\\work\\app"],
      links: { "C:\\work\\link": "C:\\work\\app" },
    });
    const body = {
      Image: "app",
      HostConfig: {
        Binds: ["/c/work/link:/app:ro", "data:/data"],
        Mounts: [
          { Type: "bind", Source: "c:/work/app", Target: "/src" },
          { Type: "volume", Source: "data", Target: "/d" },
        ],
        Memory: 1,
      },
    };
    const checked = await resolveWindowsFolders(["/c/work/link", "c:/work/app"], files);
    expect(windowsBindsAsChecked(body, checked)).toEqual({
      Image: "app",
      HostConfig: {
        Binds: ["C:\\work\\app:/app:ro", "data:/data"],
        Mounts: [
          { Type: "bind", Source: "C:\\work\\app", Target: "/src" },
          { Type: "volume", Source: "data", Target: "/d" },
        ],
        Memory: 1,
      },
    });
  });
});
