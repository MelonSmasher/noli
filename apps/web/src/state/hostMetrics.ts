import type { EnvironmentId } from "@noli/contracts";
import {
  createHostMetricsAtomFamily,
  type HostMetricsHistory,
} from "@noli/client-runtime/state/host-metrics";

import { connectionAtomRuntime } from "../connection/runtime";
import { useServerConfigs } from "./entities";
import { useEnvironmentQuery } from "./query";

const hostMetrics = createHostMetricsAtomFamily(connectionAtomRuntime);

/**
 * Load on the environment's machine while `enabled`, measured by that machine's own server. An
 * environment that does not advertise host metrics (an older peer) is never asked.
 */
export function useHostMetrics(
  environmentId: EnvironmentId,
  enabled: boolean,
): HostMetricsHistory | null {
  const supported =
    useServerConfigs().get(environmentId)?.environment.capabilities.hostMetrics === true;
  const { data } = useEnvironmentQuery(
    enabled && supported ? hostMetrics({ environmentId, input: {} }) : null,
  );
  return data;
}
