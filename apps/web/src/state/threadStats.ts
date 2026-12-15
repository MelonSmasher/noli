import type { EnvironmentId, ThreadId } from "@noli/contracts";
import {
  createThreadStatsAtomFamily,
  deriveThreadStatsDisplay,
  type ThreadStatsDisplay,
} from "@noli/client-runtime/state/thread-stats";

import { connectionAtomRuntime } from "../connection/runtime";
import { useServerConfigs } from "./entities";
import { useEnvironmentQuery } from "./query";

const threadStats = createThreadStatsAtomFamily(connectionAtomRuntime);

/**
 * The thread's cost and output rate while `enabled`. An environment that does not advertise
 * thread statistics (an older peer) is never asked, and shows neither.
 */
export function useThreadStats(
  environmentId: EnvironmentId,
  threadId: ThreadId | null,
  enabled: boolean,
): ThreadStatsDisplay {
  const supported =
    useServerConfigs().get(environmentId)?.environment.capabilities.threadStats === true;
  const { data } = useEnvironmentQuery(
    enabled && supported && threadId !== null
      ? threadStats({ environmentId, input: { threadId } })
      : null,
  );
  return deriveThreadStatsDisplay(data);
}
