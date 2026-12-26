import { RegistryContext, useAtomSet, useAtomValue } from "@effect/atom-react";
import { meshInstanceId } from "@noli/client-runtime/connection";
import { type EnvironmentId, type MeshUpdateStatus, meshUpdateRunning } from "@noli/contracts";
import * as Cause from "effect/Cause";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import { AsyncResult, Atom, type AtomRegistry } from "effect/reactivity";
import { useGT, useMessages } from "gt-react";
import { useContext } from "react";

import { useLocalStorage } from "../hooks/useLocalStorage";
import { randomUUID } from "../lib/utils";
import {
  followServerUpdate,
  isUpdateRefusal,
  meshRequestUpdate,
  meshServerUpdateAtom,
  meshServerUpdateRecheckAtom,
} from "../mesh/updates";
import { environmentIdsKey } from "../state/environmentAtomList";
import { useEnvironments, usePrimaryEnvironmentId } from "../state/environments";
import { serverEnvironment } from "../state/server";
import { useAtomCommand } from "../state/use-atom-command";
import { getDesktopUpdatesBridge } from "./desktopUpdates";
import {
  appKey,
  appUpdateItem,
  dismissalId,
  lostAppUpdateItem,
  machinesToAsk,
  toolUpdateItems,
  type StartedUpdates,
  type UpdateNoticeItem,
  type UpdateTarget,
} from "./updateNotices.logic";
import { managedToolsMaintainAtom, managedToolsStatesAtom } from "./useManagedTool";

const DISMISSED_KEY = "noli:update-notices:dismissed";
const MAX_DISMISSED = 50;
const Dismissed = Schema.Array(Schema.String);
const NONE_DISMISSED: ReadonlyArray<string> = [];

interface LocalState {
  readonly started: StartedUpdates;
  readonly pending: ReadonlySet<string>;
}
// Kept alive: an update clicked here outlives a sidebar that closes while it runs.
const localAtom = Atom.make<LocalState>({
  started: new Map<string, string>(),
  pending: new Set<string>(),
} satisfies LocalState).pipe(Atom.keepAlive, Atom.withLabel("update-notices:local"));

const KEY_DELIMITER = "\u0000";
type AppStatus = {
  readonly instanceId: string | null;
  readonly result: AsyncResult.AsyncResult<MeshUpdateStatus, unknown>;
};
/** Noli's own update on each listed machine, asked through `environmentId`; "" is that machine. */
const appStatusesFamily = Atom.family((key: string) => {
  const [environmentId = "", ...instanceIds] = key.split(KEY_DELIMITER);
  return Atom.make((get): ReadonlyArray<AppStatus> =>
    instanceIds.map((id) => {
      const instanceId = id === "" ? null : id;
      const update = meshServerUpdateAtom(environmentId as EnvironmentId, instanceId);
      get(meshServerUpdateRecheckAtom(update));
      return { instanceId, result: get(update) };
    }),
  ).pipe(Atom.withLabel("update-notices:apps"));
});
const noAppStatusesAtom = Atom.make((): ReadonlyArray<AppStatus> => []);

/**
 * Every update a click here can install: each tool, and Noli itself, on this machine and on each
 * connected paired one. A machine that would refuse this session shows nothing.
 */
export function useUpdateNotices() {
  const gt = useGT();
  const messages = useMessages();
  const registry = useContext(RegistryContext);
  const { environments } = useEnvironments();
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const local = useAtomValue(localAtom);
  const setLocal = useAtomSet(localAtom);
  const [dismissed, setDismissed] = useLocalStorage(DISMISSED_KEY, NONE_DISMISSED, Dismissed);
  const install = useAtomCommand(serverEnvironment.installManagedTool, gt`Install tool`);
  const update = useAtomCommand(meshRequestUpdate, gt`Update Noli`);

  const thisMachine =
    environments.length > 1
      ? (environments.find((entry) => entry.environmentId === primaryEnvironmentId)?.label ?? null)
      : null;

  const withTools = environments.filter(
    (environment) =>
      environment.connection.phase === "connected" &&
      environment.serverConfig?.environment.capabilities.managedTools === true,
  );
  const maintain = useAtomValue(
    managedToolsMaintainAtom(environmentIdsKey(withTools.map((entry) => entry.environmentId))),
  );
  const toolMachines = withTools.filter((_, index) => maintain[index] === true);
  const toolStates = useAtomValue(
    managedToolsStatesAtom(environmentIdsKey(toolMachines.map((entry) => entry.environmentId))),
  );

  const mayUpdatePaired = useAtomValue(meshRequestUpdate.permissionAtom(primaryEnvironmentId));
  const mayUpdateThis = useAtomValue(meshRequestUpdate.permissionAtom(primaryEnvironmentId, {}));
  const pairedEnvironments = environments.flatMap((environment) => {
    const instanceId = meshInstanceId(environment.entry.target);
    return instanceId === null ? [] : [{ environment, instanceId }];
  });
  const pairedMaintain = useAtomValue(
    managedToolsMaintainAtom(
      environmentIdsKey(pairedEnvironments.map(({ environment }) => environment.environmentId)),
    ),
  );
  const paired = machinesToAsk(
    pairedEnvironments.map(({ environment, instanceId }, index) => ({
      instanceId,
      label: environment.label,
      connected: environment.connection.phase === "connected",
      maintained: pairedMaintain[index] === true,
      behind: environment.connection.versionSkew?.behind === "server",
    })),
    (instanceId) =>
      primaryEnvironmentId !== null && local.started.has(appKey(primaryEnvironmentId, instanceId)),
  );
  const asked = [
    // The desktop app shows its own update in its own notice.
    ...(mayUpdateThis && getDesktopUpdatesBridge() === undefined ? [""] : []),
    ...(mayUpdatePaired ? paired.map((machine) => machine.instanceId) : []),
  ];
  const appStatuses = useAtomValue(
    primaryEnvironmentId === null || asked.length === 0
      ? noAppStatusesAtom
      : appStatusesFamily([primaryEnvironmentId, ...asked].join(KEY_DELIMITER)),
  );

  const apps = appStatuses.flatMap(({ instanceId, result }) => {
    if (primaryEnvironmentId === null) return [];
    const machine =
      instanceId === null
        ? thisMachine
        : (paired.find((server) => server.instanceId === instanceId)?.label ?? null);
    const app = { environmentId: primaryEnvironmentId, instanceId };
    const context = { ...local, machine };
    const last = Option.getOrNull(AsyncResult.value(result));
    if (AsyncResult.isFailure(result)) {
      const silent = !isUpdateRefusal(Cause.squash(result.cause));
      const lost = silent && last !== null && meshUpdateRunning(last);
      const item = lost ? lostAppUpdateItem(app, context, messages) : null;
      return item === null ? [] : [{ item, from: "" }];
    }
    const item = last === null ? null : appUpdateItem(app, last, context, messages);
    return item === null || last === null ? [] : [{ item, from: last.version }];
  });
  const tools = toolMachines.flatMap((environment, index) => {
    const state = toolStates[index];
    if (state === undefined || !AsyncResult.isSuccess(state)) return [];
    const machine = environments.length > 1 ? environment.label : null;
    return toolUpdateItems(
      environment.environmentId,
      state.value,
      { ...local, machine },
      messages,
    ).map((item) => ({ item, from: installedVersion(state.value, item) }));
  });
  const all = [...apps, ...tools];
  const hidden = new Set(dismissed);

  const start = async (item: UpdateNoticeItem) => {
    const { target, key } = item;
    if (target === null || local.pending.has(key)) return;
    const from = all.find((entry) => entry.item.key === key)?.from ?? "";
    setLocal((current) => ({
      started: new Map(current.started).set(key, from),
      pending: new Set(current.pending).add(key),
    }));
    const accepted = await (target.kind === "tool" ? startTool(target) : startApp(target));
    setLocal((current) => {
      const pending = new Set(current.pending);
      pending.delete(key);
      const started = new Map(current.started);
      if (!accepted) started.delete(key);
      return { started, pending };
    });
  };
  const startTool = async (target: Extract<UpdateTarget, { kind: "tool" }>) => {
    const { environmentId, tool, offerId } = target;
    const operationId = randomUUID();
    const result = await install({ environmentId, input: { tool, offerId, operationId } });
    if (result._tag !== "Success") return false;
    // The answer can overtake the state it changed; showing the offer again would invite a click.
    await shows(registry, managedToolsStatesAtom(environmentIdsKey([environmentId])), ([state]) =>
      state !== undefined && AsyncResult.isSuccess(state)
        ? state.value.tools.some(
            (status) => status.tool === tool && status.operation?.id === result.value.id,
          )
        : false,
    );
    return true;
  };
  const startApp = async (target: Extract<UpdateTarget, { kind: "app" }>) => {
    const { environmentId, instanceId, release } = target;
    const result = await update({
      environmentId,
      input: { ...(instanceId === null ? {} : { instanceId }), release },
    });
    if (result._tag !== "Success") {
      // It may have started anyway, or no longer be allowed: ask rather than keep the old offer.
      registry.refresh(meshServerUpdateAtom(environmentId, instanceId));
      return false;
    }
    followServerUpdate(registry, environmentId, instanceId, result.value);
    await shows(registry, meshServerUpdateAtom(environmentId, instanceId), (status) =>
      Option.contains(AsyncResult.value(status), result.value),
    );
    return meshUpdateRunning(result.value);
  };

  return {
    items: all.map((entry) => entry.item).filter((item) => !hidden.has(dismissalId(item) ?? "")),
    start,
    dismiss: (item: UpdateNoticeItem) => {
      const id = dismissalId(item);
      if (id !== null) {
        setDismissed((current) => [...new Set([...current, id])].slice(-MAX_DISMISSED));
      }
      setLocal((current) => {
        const started = new Map(current.started);
        started.delete(item.key);
        return { ...current, started };
      });
    },
  };
}

const SHOWN_WITHIN_MS = 5_000;
/** Waits until `atom` shows what was just accepted, or for a moment at most. */
function shows<A>(
  registry: AtomRegistry.AtomRegistry,
  atom: Atom.Atom<A>,
  accepted: (value: A) => boolean,
): Promise<void> {
  return new Promise((resolve) => {
    const done = () => {
      clearTimeout(timer);
      queueMicrotask(() => stop());
      resolve();
    };
    const timer = setTimeout(done, SHOWN_WITHIN_MS);
    const stop = registry.subscribe(atom, (value) => (accepted(value) ? done() : undefined), {
      immediate: true,
    });
  });
}

function installedVersion(
  state: Parameters<typeof toolUpdateItems>[1],
  item: UpdateNoticeItem,
): string | undefined {
  const { target } = item;
  const status =
    target?.kind === "tool" ? state.tools.find((tool) => tool.tool === target.tool) : undefined;
  return status?.active?.version;
}
