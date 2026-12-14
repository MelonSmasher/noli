// oxlint-disable effecttsgo/node-builtin-import -- runs before any layer: pre-ready Electron setup already writes into the home.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { findLegacyNoliHomeMarker, legacyNoliHomeMessage } from "@noli/shared/legacyNoliHome";
import * as Option from "effect/Option";
import * as Electron from "electron";
import { msg } from "gt-i18n";

import { m } from "../i18n/messages.ts";
import { resolveDesktopBaseDir } from "./DesktopStatePaths.ts";

/** The Noli 0.1.x marker in this app's home, decided by `lstat` alone. */
export function findDesktopLegacyNoliHomeMarker(input: {
  readonly env: NodeJS.ProcessEnv;
  readonly homeDirectory: string;
}): string | undefined {
  const baseDir = resolveDesktopBaseDir({
    homeDirectory: input.homeDirectory,
    joinPath: NodePath.join,
    noliHome: Option.fromUndefinedOr(input.env.NOLI_HOME),
  });
  return findLegacyNoliHomeMarker((probe) => {
    try {
      const stats = NodeFS.lstatSync(NodePath.join(baseDir, probe), { throwIfNoEntry: false });
      if (stats === undefined) return "missing";
      return stats.isDirectory() ? "directory" : "other";
    } catch {
      return "missing";
    }
  });
}

/** Reports the refusal as a startup failure and exits; nothing else in the app starts. */
export function refuseLegacyNoliHome(marker: string): void {
  const message = legacyNoliHomeMessage(marker);
  process.stderr.write(`${message}\n`);
  void Electron.app.whenReady().then(() => {
    Electron.dialog.showErrorBox(m(msg("Noli could not start")), message);
    Electron.app.exit(1);
  });
}
