// oxlint-disable effecttsgo/node-builtin-import -- electron-builder afterPack hook: a plain async function with no Effect runtime
import * as NodeFSP from "node:fs/promises";
import * as NodeModule from "node:module";
import * as NodePath from "node:path";

import { scanGlibcNeeds } from "./linux-glibc.ts";

const prepareServerCompileCache: (context: AfterPackContext) => Promise<void> =
  NodeModule.createRequire(import.meta.url)("./prepare-server-compile-cache.cjs");

interface AfterPackContext {
  readonly appOutDir: string;
  readonly electronPlatformName: string;
}

// Electron's Linux zips can ship world-writable files (44.10.0 has 0777 binaries), and
// electron-builder copies zip modes verbatim into the AppImage.
export default async function afterPack(context: AfterPackContext): Promise<void> {
  await prepareServerCompileCache(context);
  await removeSharedWriteAccess(context.appOutDir);
  // Refuses any packaged ELF that needs a newer glibc than the build ceiling.
  await scanGlibcNeeds(context.appOutDir);
}

// Walks by hand: recursive readdir follows directory symlinks out of the app folder.
export async function removeSharedWriteAccess(path: string): Promise<void> {
  const stats = await NodeFSP.lstat(path);
  if (stats.isSymbolicLink()) return;
  if (stats.mode & 0o022) await NodeFSP.chmod(path, stats.mode & 0o7755);
  if (!stats.isDirectory()) return;
  for (const entry of await NodeFSP.readdir(path)) {
    await removeSharedWriteAccess(NodePath.join(path, entry));
  }
}
