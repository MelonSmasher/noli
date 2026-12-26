// oxlint-disable effecttsgo/node-builtin-import -- fsync needs a file handle; effect/FileSystem exposes none for folders.
import * as NodeFSP from "node:fs/promises";

/** Persists a folder's entries, after a rename or create inside it. */
export async function syncDir(path: string): Promise<void> {
  const handle = await NodeFSP.open(path, "r");
  try {
    await handle.sync().catch((error: NodeJS.ErrnoException) => {
      // Windows cannot flush a folder and answers EPERM; it journals the entries itself.
      if (error.code !== "EPERM") throw error;
    });
  } finally {
    await handle.close();
  }
}

export async function syncFile(path: string): Promise<void> {
  const handle = await NodeFSP.open(path, "r+");
  try {
    await handle.sync();
  } finally {
    await handle.close();
  }
}
