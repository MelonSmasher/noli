// oxlint-disable effecttsgo/node-builtin-import -- Runs the rendered launcher in a real shell.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import * as Option from "effect/Option";
import { describe, expect, it } from "vite-plus/test";

import type { DesktopBackendStartConfig } from "../backend/DesktopBackendManager.ts";
import {
  hostPath,
  parseFlatpakInfo,
  renderFlatpakCliShim,
  stableHostFiles,
  wrapBackendStartConfig,
} from "./FlatpakHost.ts";

const DEPLOYMENT =
  "/home/me/.local/share/flatpak/app/codes.noli.Noli/x86_64/stable/83b5b792ad97a08ae1e65d050fa68f66a7c802d6e84d9ee99d3fea8a833be72e/files";
const STABLE = "/home/me/.local/share/flatpak/app/codes.noli.Noli/current/active/files";
const INFO = { appId: "codes.noli.Noli", appPath: DEPLOYMENT };

describe("parseFlatpakInfo", () => {
  it("reads the app id and the deployment the host sees", () => {
    const text = [
      "[Application]",
      "name=codes.noli.Noli",
      "runtime=runtime/org.freedesktop.Platform/x86_64/25.08",
      "",
      "[Instance]",
      "instance-id=1234",
      `app-path=${DEPLOYMENT}`,
      "",
    ].join("\n");
    expect(parseFlatpakInfo(text)).toEqual(INFO);
  });

  it("refuses a file without an absolute, plain deployment path", () => {
    expect(parseFlatpakInfo("[Application]\nname=codes.noli.Noli\n")).toBeNull();
    expect(
      parseFlatpakInfo("[Application]\nname=a.b.C\n[Instance]\napp-path=relative/files\n"),
    ).toBeNull();
    expect(
      parseFlatpakInfo("[Application]\nname=a.b.C\n[Instance]\napp-path=/x/../etc/files\n"),
    ).toBeNull();
  });
});

describe("host paths", () => {
  it("follows the current deployment so launchers survive updates", () => {
    expect(stableHostFiles(INFO)).toBe(STABLE);
    expect(hostPath(INFO, "/app/lib/noli/noli")).toBe(`${STABLE}/lib/noli/noli`);
    expect(hostPath(INFO, "/home/me/.noli")).toBe("/home/me/.noli");
    expect(hostPath(INFO, "/apps/elsewhere")).toBe("/apps/elsewhere");
  });

  it("keeps a deployment path it does not recognise", () => {
    const odd = { appId: "codes.noli.Noli", appPath: "/opt/somewhere/files" };
    expect(stableHostFiles(odd)).toBe("/opt/somewhere/files");
  });
});

describe("renderFlatpakCliShim", () => {
  it("runs the headless CLI with this install's home", () => {
    const root = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-flatpak-shim-"));
    try {
      const executable = NodePath.join(root, "noli");
      NodeFS.writeFileSync(
        executable,
        '#!/bin/sh\nprintf "%s|%s|%s\\n" "$NOLI_HOME" "$NOLI_CLI_PATH" "$*"\n',
        { mode: 0o755 },
      );
      const shim = NodePath.join(root, "shim");
      NodeFS.writeFileSync(
        shim,
        renderFlatpakCliShim({ executable, shimPath: shim, noliHome: "/h", marker: "MARK" }),
        { mode: 0o755 },
      );
      const output = NodeChildProcess.execFileSync(shim, ["status", "--json"], {
        encoding: "utf8",
        env: { PATH: "/usr/bin:/bin" },
      });
      expect(output).toBe(`/h|${shim}|status --json\n`);
      expect(NodeFS.readFileSync(shim, "utf8")).toContain("# MARK\n");
    } finally {
      NodeFS.rmSync(root, { recursive: true, force: true });
    }
  });
});

describe("wrapBackendStartConfig", () => {
  const config: DesktopBackendStartConfig = {
    executablePath: "/app/noli/noli",
    entryPath: "/app/noli/resources/app.asar/apps/server/dist/bin.mjs",
    cwd: "/app/noli/resources",
    httpBaseUrl: new URL("http://127.0.0.1:3773"),
    args: [
      "--require",
      "/cache.cjs",
      "/app/noli/resources/app.asar/bin.mjs",
      "--bootstrap-fd",
      "3",
    ],
    env: {
      ELECTRON_RUN_AS_NODE: "1",
      NOLI_DESKTOP_SHELL_DISCOVERY_PENDING: "1",
      NOLI_CLI_PATH: "/home/me/.noli/bin/noli",
      NOLI_OTLP_TRACES_URL: undefined,
    },
    extendEnv: true,
    bootstrap: {
      mode: "desktop",
      noBrowser: true,
      port: 3773,
      noliHome: "/home/me/.noli",
      desktopBootstrapToken: "token",
      shellEnvironmentPrepared: true,
      desktopTelemetryFd: 4,
      desktopTelemetryControlFd: 5,
      desktopBrowserFd: 6,
      desktopBrowserControlFd: 7,
      resourceMonitorPath: "/app/noli/resources/resource-monitor/noli-resource-monitor",
      meshHelperPath: "/app/noli/resources/mesh/noli-mesh",
    },
    bootstrapDelivery: "fd3",
    captureOutput: true,
    preflightFailure: Option.none(),
  };

  it("runs the headless server on the host with every descriptor and only set variables", () => {
    const wrapped = wrapBackendStartConfig(INFO, config, "/home/me");
    expect(wrapped.executablePath).toBe("/usr/bin/flatpak-spawn");
    expect(wrapped.entryPath).toBe("/app/lib/noli/noli");
    expect(wrapped.args).toEqual([
      "--host",
      "--watch-bus",
      "--directory=/home/me",
      "--forward-fd=3",
      "--forward-fd=4",
      "--forward-fd=5",
      "--forward-fd=6",
      "--forward-fd=7",
      "--env=NOLI_DESKTOP_SHELL_DISCOVERY_PENDING=1",
      "--env=NOLI_CLI_PATH=/home/me/.noli/bin/noli",
      `${STABLE}/lib/noli/noli`,
      "--bootstrap-fd",
      "3",
    ]);
    expect(wrapped.bootstrap).toMatchObject({
      noliHome: "/home/me/.noli",
      shellEnvironmentPrepared: false,
      resourceMonitorPath: `${STABLE}/noli/resources/resource-monitor/noli-resource-monitor`,
      meshHelperPath: `${STABLE}/noli/resources/mesh/noli-mesh`,
    });
    expect(wrapped.bootstrapDelivery).toBe("fd3");
  });
});
