/**
 * Electron's main process reads any path through a `.asar` file as an archive, so unpacking,
 * removing or walking a `Noli.app` (which holds `Contents/Resources/app.asar`) fails with
 * "Invalid package". `process.noAsar` turns that off; it is process-wide, so it stays off only
 * while bundle work runs and returns to its previous value when the last such operation ends.
 */
const host = process as { noAsar?: boolean };
let depth = 0;
let previous: boolean | undefined;

export async function withoutAsar<T>(work: () => Promise<T>): Promise<T> {
  if (depth++ === 0) {
    previous = host.noAsar;
    host.noAsar = true;
  }
  try {
    return await work();
  } finally {
    if (--depth === 0) {
      if (previous === undefined) delete host.noAsar;
      else host.noAsar = previous;
    }
  }
}
