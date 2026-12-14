import * as Schema from "effect/Schema";

/** Paired servers this device reached, by Mesh instance id, with what each says of its uptime. */
export const LaunchMeshServers = Schema.Record(
  Schema.String,
  Schema.Struct({ alwaysOn: Schema.optionalKey(Schema.Boolean) }),
);
export type LaunchMeshServers = typeof LaunchMeshServers.Type;

export const NO_LAUNCH_MESH_SERVERS: LaunchMeshServers = {};

/** `current` with this server reached, or `current` itself when nothing changed. */
export function rememberLaunchServer(
  current: LaunchMeshServers,
  instanceId: string,
  alwaysOn: boolean | undefined,
): LaunchMeshServers {
  const known = current[instanceId];
  if (known !== undefined && known.alwaysOn === alwaysOn) return current;
  return { ...current, [instanceId]: alwaysOn === undefined ? {} : { alwaysOn } };
}

/** `current` without the servers `keep` refuses, or `current` itself when it keeps them all. */
export function keepLaunchServers(
  current: LaunchMeshServers,
  keep: (instanceId: string) => boolean,
): LaunchMeshServers {
  const kept = Object.entries(current).filter(([instanceId]) => keep(instanceId));
  return kept.length === Object.keys(current).length ? current : Object.fromEntries(kept);
}

/** Whether a launch has a paired server to wait for: one not known to be often offline. */
export function waitsForLaunchServers(servers: LaunchMeshServers): boolean {
  return Object.values(servers).some((server) => server.alwaysOn !== false);
}

/**
 * Whether a launch can show: every registered environment has its threads (cached or live) or
 * has settled, and every paired server reached last time is registered. A server that says it is
 * often offline is not waited for (docs/internals/09_connection-runtime.md).
 */
export function pairedMachinesShown(input: {
  readonly launchServers: LaunchMeshServers;
  /** Mesh instance ids with an environment in the catalog. */
  readonly registered: ReadonlySet<string>;
  readonly shellsBootstrapped: boolean;
}): boolean {
  return (
    input.shellsBootstrapped &&
    Object.entries(input.launchServers).every(
      ([instanceId, server]) => server.alwaysOn === false || input.registered.has(instanceId),
    )
  );
}

/**
 * The environments a launch does not wait for the threads of: those of paired machines often
 * offline, except the one whose thread the launch opens (docs/internals/09_connection-runtime.md).
 */
export function skippedAtLaunch(
  meshEnvironments: ReadonlyArray<readonly [environmentId: string, instanceId: string]>,
  launchServers: LaunchMeshServers,
  openedEnvironmentId: string | undefined,
): ReadonlySet<string> {
  return new Set(
    meshEnvironments
      .filter(
        ([environmentId, instanceId]) =>
          launchServers[instanceId]?.alwaysOn === false && environmentId !== openedEnvironmentId,
      )
      .map(([environmentId]) => environmentId),
  );
}

/**
 * Resolves once `subscribe` reports true, or after `capMs`, with a release that ends the
 * subscription. The caller renders, then releases.
 */
export function waitUntilShown(
  subscribe: (onChange: (shown: boolean) => void) => () => void,
  capMs: number,
): Promise<() => void> {
  return new Promise((resolve) => {
    let unsubscribe: (() => void) | undefined;
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      resolve(() => unsubscribe?.());
    };
    const timer = setTimeout(finish, capMs);
    unsubscribe = subscribe((shown) => {
      if (shown) finish();
    });
  });
}
