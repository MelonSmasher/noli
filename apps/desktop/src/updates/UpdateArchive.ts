/**
 * Unpacks a macOS `.app.tar.gz` update with the shared archive rules, inside one top-level `*.app`
 * folder. The bundle's code signature is checked after this, so anything the archive carries
 * beyond these rules still has to match the signed bundle.
 */
import {
  extractUpdateArchive,
  isUpdateArchiveError,
  type UpdateArchiveError,
} from "@noli/shared/updateArchive";
import { msg } from "gt-i18n";

import { m } from "../i18n/messages.ts";

function archiveMessage({ code, path: rawPath }: UpdateArchiveError): string {
  const path = rawPath ?? "";
  switch (code) {
    case "truncated":
      return m(msg("The update archive is truncated."));
    case "bad_header":
      return m(msg("The update archive has a bad header."));
    case "bad_extended_header":
      return m(msg("The update archive has a bad extended header."));
    case "bad_checksum":
      return m(msg("The update archive has a bad header checksum."));
    case "bad_size":
      return m(msg("The update archive has a bad entry size."));
    case "absolute_path":
      return m(msg`The update archive has an absolute path: ${{ path }}`);
    case "parent_path":
      return m(msg`The update archive has a path outside the app: ${{ path }}`);
    case "link_write":
      return m(msg`The update archive writes through a link: ${{ path }}`);
    case "top_folder":
      return m(msg("The update archive must hold exactly one app bundle."));
    case "replaces_file":
      return m(msg`The update archive replaces a file with a folder: ${{ path }}`);
    case "link_outside":
      return m(msg`The update archive links outside the app: ${{ path }}`);
    case "bad_hard_link":
      return m(msg`The update archive has a bad hard link: ${{ path }}`);
    case "unsupported_entry":
    // Strict-mode refusals; the desktop extracts in the default mode and never sees them.
    case "link":
    case "duplicate_entry":
    case "entry_limit":
    case "file_limit":
    case "total_limit":
    case "depth_limit":
    case "ratio_limit":
    case "bad_path":
      return m(msg`The update archive has an unsupported entry: ${{ path }}`);
    case "empty":
      return m(msg("The update archive holds no app bundle."));
  }
}

/**
 * Unpacks `archivePath` into the empty folder `destination` and returns the path of the single
 * `.app` bundle it holds.
 */
export async function extractAppArchive(archivePath: string, destination: string): Promise<string> {
  try {
    return await extractUpdateArchive(archivePath, destination, (top) => top.endsWith(".app"));
  } catch (error) {
    if (isUpdateArchiveError(error)) throw new Error(archiveMessage(error), { cause: error });
    throw error;
  }
}
