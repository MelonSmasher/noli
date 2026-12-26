// oxlint-disable effecttsgo/node-builtin-import -- resolves bind sources through junctions and links on the host's own disk.
import * as Context from "effect/Context";
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";

/**
 * What a bind source names on a Windows host. Docker's clients, its Windows daemon and Docker
 * Desktop's VM read a path's many spellings differently, so only one shape is checked and passed
 * on: a plain folder on a drive, `C:\work\app`. The rest is the engine or refused.
 */
export type WindowsSource =
  /** `path` is absolute and lexically final: a drive letter, `\` between parts, no `.` or `..`. */
  | { readonly kind: "folder"; readonly path: string }
  /** Whatever it leads to can drive the engine: any named pipe, or the VM's own Docker socket. */
  | { readonly kind: "engine" }
  | { readonly kind: "unchecked"; readonly reason: string };

const DRIVE = /^(?:\\\\\?\\)?([A-Za-z]):([\\/].*)$/s;
const PIPE = /^[\\/]{2}[.?][\\/]pipe(?:[\\/]|$)/i;
/**
 * Where Linux shows the host's drives: Git Bash's `/c`, compose's `//c`, and the folders Docker
 * Desktop and WSL mount them under, which `docker inspect` answers with.
 */
const DRIVE_IN_LINUX =
  /^(?:\/run\/desktop\/mnt\/host|\/host_mnt|\/mnt\/host|\/mnt|\/)?\/([A-Za-z])(\/.*)?$/s;
const VM_ENGINE_SOCKET =
  /^\/+(?:var\/+)?run\/+(?:docker[^/]*\.sock[^/]*|containerd(?:\/.*)?|host-services(?:\/.*)?|guest-services(?:\/.*)?)$/;

/** Names Windows gives to devices, with any extension. */
const DEVICE_NAME = /^(?:con|prn|aux|nul|conin\$|conout\$|clock\$|(?:com|lpt)[0-9¹²³])\s*(?:\.|$)/i;
const NOT_IN_A_NAME = /[<>:"|?*\u0000-\u001f]/;

/** The folder's parts, or null when Windows would open something other than what is written. */
function folderParts(rest: string, verbatim: boolean): ReadonlyArray<string> | null {
  // Under `\\?\` nothing is normalized, so `/`, `.` and `..` would be parts of names.
  if (verbatim && rest.includes("/")) return null;
  const parts: Array<string> = [];
  for (const part of rest.split(/[\\/]/)) {
    if (part === "") continue;
    if (part === "." || part === "..") {
      if (verbatim) return null;
      if (part === "..") parts.pop();
      continue;
    }
    // Windows drops trailing dots and spaces, so `app.` and `app` are one folder to some callers.
    if (NOT_IN_A_NAME.test(part) || /[. ]$/.test(part) || DEVICE_NAME.test(part)) return null;
    parts.push(part);
  }
  return parts;
}

const folder = (letter: string, rest: string, verbatim: boolean): WindowsSource => {
  const parts = folderParts(rest, verbatim);
  return parts === null
    ? { kind: "unchecked", reason: "Windows doesn't open that path as it is written" }
    : { kind: "folder", path: `${letter.toUpperCase()}:\\${parts.join("\\")}` };
};

/** Docker for Windows listens on one, and so do its helpers, under names that change. */
export const isWindowsPipe = (source: string) => PIPE.test(source);

export function windowsSource(source: string): WindowsSource {
  if (isWindowsPipe(source) || VM_ENGINE_SOCKET.test(source)) return { kind: "engine" };
  const drive = DRIVE.exec(source);
  if (drive !== null) return folder(drive[1]!, drive[2]!, source.startsWith("\\"));
  const shared = DRIVE_IN_LINUX.exec(source);
  if (shared !== null) return folder(shared[1]!, shared[2] ?? "/", false);
  if (/^[\\/]{2}/.test(source)) {
    return { kind: "unchecked", reason: "it is a network or device path, not a folder on a drive" };
  }
  return source.startsWith("/")
    ? { kind: "unchecked", reason: "it is inside Docker's own virtual machine" }
    : { kind: "unchecked", reason: "it isn't a full path to a folder on a drive" };
}

/** `[source:]target[:mode]` as a bind string, one way or not at all. */
const SOURCE = String.raw`(?:\\\\\?\\)?[A-Za-z]:[\\/][^:]*|[\\/][^:]*|[A-Za-z0-9][A-Za-z0-9_.-]+`;
const BIND = new RegExp(
  String.raw`^(${SOURCE}):(\/[^:]*|[A-Za-z]:(?:[\\/][^:]*)?)(:[A-Za-z][A-Za-z,_-]*)?$`,
);

export interface WindowsBind {
  readonly source: string;
  /** The target and mode, from the colon after the source. */
  readonly rest: string;
  /** The source is a volume's name, not a path. */
  readonly volume: boolean;
}

/**
 * A `Binds` entry's parts. The Windows and Linux daemons split one differently (`x:/data` is a
 * folder to one, a volume named `x` to the other), so null for any that reads as neither
 * `C:\folder:/target` nor `volume:/target`. A pipe as the target only goes with a pipe source.
 */
export function windowsBind(spec: string): WindowsBind | null {
  const match = BIND.exec(spec);
  if (match === null) return null;
  const source = match[1]!;
  return {
    source,
    rest: spec.slice(source.length),
    volume: !/^[\\/]|^[A-Za-z]:/.test(source),
  };
}

/**
 * Lower case as the Windows daemon writes a bind before it opens it: one character for one, or
 * null for the character that has no such lower case.
 */
export function windowsLowerCase(path: string): string | null {
  let lowered = "";
  for (const character of path) {
    const lower = character.toLowerCase();
    if ([...lower].length !== 1) return null;
    lowered += lower;
  }
  return lowered;
}

export const sameWindowsPath = (left: string, right: string) => {
  const lowered = windowsLowerCase(left);
  return lowered !== null && lowered === windowsLowerCase(right);
};

export interface WindowsFiles {
  readonly realpath: (path: string) => Promise<string>;
  readonly lstat: (path: string) => Promise<{ readonly isDirectory: () => boolean }>;
}

/** The disk that bind sources are resolved on; a test gives its own. */
export const WindowsFiles = Context.Reference<WindowsFiles>("noli/docker/WindowsFiles", {
  defaultValue: () => ({
    realpath: (path) => NodeFSP.realpath(path),
    lstat: (path) => NodeFSP.lstat(path),
  }),
});

const isMissing = (error: unknown) =>
  typeof error === "object" && error !== null && "code" in error && error.code === "ENOENT";

/**
 * Through every junction, link and short name, from the nearest folder that exists. Null when
 * something is there but can't be followed (a link to nowhere, or into a folder this user can't
 * open): Docker runs with more rights and might follow it.
 */
async function followed(path: string, files: WindowsFiles): Promise<string | null> {
  const missing: Array<string> = [];
  let current = path;
  for (;;) {
    try {
      const real = windowsSource(await files.realpath(current));
      if (real.kind !== "folder") return null;
      return NodePath.win32.join(real.path, ...missing.toReversed());
    } catch {
      // Not there at all, or there and closed to this user; `lstat` tells which.
    }
    const there = await files.lstat(current).then(
      () => true,
      (error: unknown) => !isMissing(error),
    );
    const parent = NodePath.win32.dirname(current);
    if (there || parent === current) return null;
    missing.push(NodePath.win32.basename(current));
    current = parent;
  }
}

/**
 * The folder to give Docker for `path`, or null when Docker could open another. An agent can make
 * the two differ: by mapping a drive letter for this user alone (`subst`), or by making a folder
 * case-sensitive, where the daemon's lower-cased spelling opens a different one.
 */
export async function resolveWindowsFolder(
  path: string,
  files: WindowsFiles,
): Promise<string | null> {
  const resolved = await followed(path, files);
  if (resolved === null) return null;
  const lowered = windowsLowerCase(resolved);
  if (lowered === null) return null;
  const drive = resolved.slice(0, 3);
  const [root, asDaemon] = await Promise.all([followed(drive, files), followed(lowered, files)]);
  return root === drive && asDaemon !== null && sameWindowsPath(asDaemon, resolved)
    ? resolved
    : null;
}

/** Each path that names a folder Noli can be sure of, as written, with where it leads. */
export async function resolveWindowsFolders(
  paths: Iterable<string>,
  files: WindowsFiles,
): Promise<ReadonlyMap<string, string>> {
  const resolved = await Promise.all(
    [...new Set(paths)].map(async (path) => {
      const named = windowsSource(path);
      if (named.kind !== "folder") return [];
      const target = await resolveWindowsFolder(named.path, files);
      return target === null ? [] : [[path, target] as const];
    }),
  );
  return new Map(resolved.flat());
}

export const isWindowsDriveRoot = (path: string) => /^[A-Za-z]:\\?$/.test(path);

type Json = Record<string, unknown>;
const isRecord = (value: unknown): value is Json =>
  typeof value === "object" && value !== null && !Array.isArray(value);

/** A container create with each folder it binds spelled as it was checked. */
export function windowsBindsAsChecked(body: Json, checked: ReadonlyMap<string, string>): Json {
  const host = body.HostConfig;
  if (!isRecord(host)) return body;
  const binds = Array.isArray(host.Binds)
    ? host.Binds.map((spec: unknown) => {
        const bind = typeof spec === "string" ? windowsBind(spec) : null;
        const path = bind === null || bind.volume ? undefined : checked.get(bind.source);
        return path === undefined ? spec : `${path}${bind!.rest}`;
      })
    : host.Binds;
  const mounts = Array.isArray(host.Mounts)
    ? host.Mounts.map((mount: unknown) => {
        if (!isRecord(mount) || mount.Type !== "bind") return mount;
        const path = typeof mount.Source === "string" ? checked.get(mount.Source) : undefined;
        return path === undefined ? mount : { ...mount, Source: path };
      })
    : host.Mounts;
  return {
    ...body,
    HostConfig: {
      ...host,
      ...(binds === undefined ? {} : { Binds: binds }),
      ...(mounts === undefined ? {} : { Mounts: mounts }),
    },
  };
}

/** Folders of the user's own that hold an engine's sockets, which nothing may mount. */
export const windowsEngineFolders = (home: string, localAppData: string | undefined) => [
  ...(localAppData ? [NodePath.win32.join(localAppData, "Docker", "run")] : []),
  NodePath.win32.join(home, ".docker", "run"),
  NodePath.win32.join(home, ".docker", "desktop"),
];
