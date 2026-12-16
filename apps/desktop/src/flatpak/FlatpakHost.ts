// oxlint-disable effecttsgo/node-builtin-import -- Read once, synchronously, by modules that run before Effect services exist.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";

import type { DesktopBackendStartConfig } from "../backend/DesktopBackendManager.ts";

/**
 * Noli's Flatpak is not a sandbox: it runs the server, and so every agent, terminal and git
 * command, on the host through `flatpak-spawn --host`. The server is the headless `noli` the
 * Flatpak carries in `/app/lib/noli`, because the Electron binary needs the runtime's libraries.
 */
export interface FlatpakInfo {
  readonly appId: string;
  /** The deployment's `files` folder as the host sees it; every update moves it. */
  readonly appPath: string;
}

/** `/.flatpak-info` is a GLib key file; only `[Application] name` and `[Instance] app-path` matter. */
export const parseFlatpakInfo = (text: string): FlatpakInfo | null => {
  let section = "";
  const values = new Map<string, string>();
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    if (line.startsWith("[") && line.endsWith("]")) {
      section = line.slice(1, -1);
      continue;
    }
    const equals = line.indexOf("=");
    if (line.startsWith("#") || equals <= 0) continue;
    values.set(`${section}/${line.slice(0, equals).trim()}`, line.slice(equals + 1).trim());
  }
  const appId = values.get("Application/name");
  const appPath = values.get("Instance/app-path");
  if (!appId || !appPath?.startsWith("/") || appPath.split("/").includes("..")) return null;
  return { appId, appPath };
};

const readFlatpakInfo = (): FlatpakInfo | null => {
  try {
    return parseFlatpakInfo(NodeFS.readFileSync("/.flatpak-info", "utf8"));
  } catch {
    return null;
  }
};

/** Null outside a Flatpak. */
export const flatpakInfo = readFlatpakInfo();

/**
 * `<installation>/app/<id>/<arch>/<branch>/<commit>/files` becomes
 * `<installation>/app/<id>/current/active/files`, which follows updates, so a CLI launcher or SSH
 * `ProxyCommand` written today still works after the next `flatpak install`.
 */
export const stableHostFiles = (info: FlatpakInfo): string => {
  const parts = info.appPath.split("/");
  const [app, id] = parts.slice(-6, -4);
  if (parts.at(-1) !== "files" || app !== "app" || id !== info.appId) return info.appPath;
  return [...parts.slice(0, -4), "current", "active", "files"].join("/");
};

/** A path under `/app` as the host sees it; any other path is the same on both sides. */
export const hostPath = (info: FlatpakInfo, sandboxPath: string): string =>
  sandboxPath === "/app" || sandboxPath.startsWith("/app/")
    ? `${stableHostFiles(info)}${sandboxPath.slice("/app".length)}`
    : sandboxPath;

const SANDBOX_NOLI = "/app/lib/noli/noli";

/** The headless `noli` the Flatpak carries, as the host runs it. */
export const hostNoli = (info: FlatpakInfo) => hostPath(info, SANDBOX_NOLI);

const shellWord = (value: string) => `'${value.replaceAll("'", `'"'"'`)}'`;

/** The `noli` launcher on the host: the headless CLI needs no Electron and no mount. */
export const renderFlatpakCliShim = (input: {
  readonly executable: string;
  readonly shimPath: string;
  readonly noliHome: string;
  /** `DesktopCliShim`'s marker, which lets the app replace only a launcher it wrote. */
  readonly marker: string;
}) =>
  [
    "#!/bin/sh",
    `# ${input.marker}`,
    `export NOLI_CLI_PATH=${shellWord(input.shimPath)}`,
    `home=${shellWord(input.noliHome)}`,
    'export NOLI_HOME="${NOLI_HOME:-$home}"',
    `app=${shellWord(input.executable)}`,
    'if [ ! -x "$app" ]; then',
    '  echo "Noli has moved or been removed. Open the app once to update this command." >&2',
    "  exit 127",
    "fi",
    'exec "$app" "$@"',
    "",
  ].join("\n");

/**
 * Starts the backend on the host. `flatpak-spawn` passes only `--env` values and the listed
 * descriptors, forwards TERM to the server and exits with its status; `--watch-bus` stops the
 * server if the app dies without stopping it. The server reads the login shell's PATH itself.
 */
export const wrapBackendStartConfig = (
  info: FlatpakInfo,
  config: DesktopBackendStartConfig,
  homeDirectory: string = NodeOS.homedir(),
): DesktopBackendStartConfig => {
  const { bootstrap } = config;
  const fds = [
    3,
    bootstrap.desktopTelemetryFd,
    bootstrap.desktopTelemetryControlFd,
    bootstrap.desktopBrowserFd,
    bootstrap.desktopBrowserControlFd,
  ].filter((fd) => fd !== undefined);
  const env = Object.entries(config.env).flatMap(([name, value]) =>
    value === undefined || name === "ELECTRON_RUN_AS_NODE" ? [] : [`--env=${name}=${value}`],
  );
  const executable = hostNoli(info);
  return {
    ...config,
    executablePath: "/usr/bin/flatpak-spawn",
    // The manager checks this exists before each start, from inside the sandbox.
    entryPath: SANDBOX_NOLI,
    args: [
      "--host",
      "--watch-bus",
      `--directory=${homeDirectory}`,
      ...fds.map((fd) => `--forward-fd=${fd}`),
      ...env,
      executable,
      "--bootstrap-fd",
      "3",
    ],
    bootstrap: {
      ...bootstrap,
      shellEnvironmentPrepared: false,
      ...(bootstrap.resourceMonitorPath === undefined
        ? {}
        : { resourceMonitorPath: hostPath(info, bootstrap.resourceMonitorPath) }),
      ...(bootstrap.meshHelperPath === undefined
        ? {}
        : { meshHelperPath: hostPath(info, bootstrap.meshHelperPath) }),
    },
  };
};
