import {
  NOLI_PROJECT_FILE_NAME,
  type EnvironmentId,
  type NoliProjectFile,
  type NoliProjectFileScript,
} from "@noli/contracts";
import { parseNoliProjectFile } from "@noli/shared/noliProjectFile";

import { useProjectFileQuery } from "~/components/files/projectFilesQueryState";

const NO_SCRIPTS: ReadonlyArray<NoliProjectFileScript> = [];

export interface NoliProjectFileState {
  status: "loading" | "missing" | "invalid" | "valid";
  file: NoliProjectFile | null;
  scripts: ReadonlyArray<NoliProjectFileScript>;
  refresh: () => void;
}

export function useNoliProjectFileState(
  environmentId: EnvironmentId,
  cwd: string | null,
): NoliProjectFileState {
  const query = useProjectFileQuery(environmentId, cwd ?? "", NOLI_PROJECT_FILE_NAME, cwd !== null);
  const contents = query.data && !query.data.truncated ? query.data.contents : null;
  const isPending = query.isPending;
  const refresh = query.refresh;
  if (contents === null) {
    return {
      status: isPending ? "loading" : "missing",
      file: null,
      scripts: NO_SCRIPTS,
      refresh,
    } as const;
  }
  const file = parseNoliProjectFile(contents);
  if (file === null) {
    return { status: "invalid", file: null, scripts: NO_SCRIPTS, refresh } as const;
  }
  return { status: "valid", file, scripts: file.scripts ?? NO_SCRIPTS, refresh } as const;
}
