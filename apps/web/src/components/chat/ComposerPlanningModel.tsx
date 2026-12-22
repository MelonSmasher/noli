import {
  AuthSettingsWriteScope,
  PREWALK_PLANNER_DRIVERS,
  type EnvironmentId,
  type ModelSelection,
  type ProviderInstanceId,
  type ResolvedKeybindingsConfig,
} from "@noli/contracts";
import { useAtomValue } from "@effect/atom-react";
import { formatModelSlugName, modelSelectionsEqual, pickModelSelection } from "@noli/shared/model";
import { useGT } from "gt-react";
import { ArrowLeftIcon, ChevronUpIcon, RotateCcwIcon } from "lucide-react";
import { Activity, createContext, type ReactNode, useLayoutEffect, useRef } from "react";

import { useEnvironmentSettings, useUpdateEnvironmentSettings } from "../../hooks/useSettings";
import { useMediaQuery } from "../../hooks/useMediaQuery";
import type { ProviderInstanceEntry } from "../../providerInstances";
import { appAtomRegistry } from "../../rpc/atomRegistry";
import { serverEnvironment } from "../../state/server";
import { useEnvironmentScope } from "../../state/session";
import { SharedTooltipTrigger } from "../ui/shared-tooltip";
import { ComposerControl } from "./ComposerControl";
import { planningEdits } from "./planFirstArms";
import { ModelPickerContent, resolveModelPickerSelectedModel } from "./ModelPickerContent";
import { getDisplayModelName, type ModelEsque } from "./providerIconUtils";

function samePlanningModel(left: ModelSelection | null, right: ModelSelection | null) {
  return left === null || right === null ? left === right : modelSelectionsEqual(left, right);
}

export const PlanningTriggerContext = createContext<ReactNode>(null);

export function ComposerPlanningModel({
  environmentId,
  threadModel,
  instanceEntries,
  modelOptionsByInstance,
  active,
  onActiveChange,
  keybindings,
  terminalOpen,
  children,
}: {
  environmentId: EnvironmentId;
  threadModel: ModelSelection;
  instanceEntries: ReadonlyArray<ProviderInstanceEntry>;
  modelOptionsByInstance: ReadonlyMap<ProviderInstanceId, ReadonlyArray<ModelEsque>>;
  active: boolean;
  onActiveChange: (active: boolean) => void;
  keybindings?: ResolvedKeybindingsConfig;
  terminalOpen: boolean;
  children: ReactNode;
}) {
  const gt = useGT();
  const policy = useEnvironmentSettings(environmentId, (settings) => settings.accountRouting);
  const updateSettings = useUpdateEnvironmentSettings(environmentId);
  const canWrite = useEnvironmentScope(environmentId, AuthSettingsWriteScope);
  const editAtom = planningEdits(environmentId);
  const pending = useAtomValue(editAtom);
  const selection = pending ? pending.selection : (policy.prewalk.from ?? null);
  const shown = selection ?? threadModel;
  const threadLabel = gt({ context: "prewalk side follows the thread" })`Thread's model`;
  const planners = instanceEntries.filter((entry) =>
    PREWALK_PLANNER_DRIVERS.includes(entry.driverKind),
  );
  const save = (next: ModelSelection | null) => {
    if (!canWrite || samePlanningModel(next, selection)) return;
    appAtomRegistry.get(editAtom)?.cancel();
    const settingsAtom = serverEnvironment.settingsValueAtom(environmentId);
    let unsubscribe = () => {};
    const edit = { selection: next, cancel: () => unsubscribe() };
    const settle = () => {
      edit.cancel();
      if (appAtomRegistry.get(editAtom) === edit) appAtomRegistry.set(editAtom, null);
    };
    appAtomRegistry.set(editAtom, edit);
    unsubscribe = appAtomRegistry.subscribe(settingsAtom, (settings) => {
      if (settings && samePlanningModel(settings.accountRouting.prewalk.from ?? null, next))
        settle();
    });
    updateSettings(
      {
        accountRouting: {
          ...policy,
          prewalk: {
            auto: policy.prewalk.auto,
            ...(policy.prewalk.into === undefined ? {} : { into: policy.prewalk.into }),
            ...(next === null ? {} : { from: next }),
          },
        },
      },
      {
        onFailed: settle,
        onSaved: () => {
          const settings = appAtomRegistry.get(settingsAtom);
          if (settings && samePlanningModel(settings.accountRouting.prewalk.from ?? null, next))
            settle();
        },
      },
    );
  };
  const title = gt`Default planning model`;
  const entry = planners.find((candidate) => candidate.instanceId === shown.instanceId);
  const model = resolveModelPickerSelectedModel({
    driverKind: entry?.driverKind,
    model: shown.model,
    options: modelOptionsByInstance.get(shown.instanceId) ?? [],
  });
  const label = selection
    ? model
      ? getDisplayModelName(model)
      : formatModelSlugName(shown.model)
    : threadLabel;
  const detail = selection && entry ? [entry.displayName, label].join(" · ") : label;
  const triggerRef = useRef<HTMLButtonElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const backRef = useRef<HTMLButtonElement>(null);
  const wasActive = useRef(false);
  const coarse = useMediaQuery({ pointer: "coarse" });
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- move focus between picker pages without raising the touch keyboard
  useLayoutEffect(() => {
    if (active === wasActive.current) return;
    wasActive.current = active;
    const target = active ? (coarse ? backRef : searchRef) : triggerRef;
    target.current?.focus({ preventScroll: true });
  }, [active, coarse]);
  const back = () => onActiveChange(false);
  const trigger = (
    <SharedTooltipTrigger
      label={[title, detail].join(" · ")}
      render={
        <ComposerControl
          ref={triggerRef}
          size="xs"
          aria-label={[title, detail].join(", ")}
          disabled={!canWrite || (planners.length === 0 && !selection)}
          className="w-7 rounded-s-none border-s-border px-0"
          onClick={() => onActiveChange(true)}
        />
      }
    >
      <ChevronUpIcon aria-hidden className="size-3.5" />
    </SharedTooltipTrigger>
  );
  return (
    <>
      <Activity mode={active ? "hidden" : "visible"}>
        <PlanningTriggerContext value={trigger}>{children}</PlanningTriggerContext>
      </Activity>
      {active ? (
        <div
          role="group"
          aria-label={title}
          className="flex max-h-(--available-height) w-(--available-width) max-w-138 flex-col"
        >
          <div className="flex items-center gap-2 border-b border-border/70 px-2 py-1.5 font-chrome text-xs">
            <ComposerControl ref={backRef} aria-label={gt`Back`} onClick={back}>
              <ArrowLeftIcon aria-hidden />
            </ComposerControl>
            <div className="min-w-0 flex-1">
              <div className="font-medium">{title}</div>
              <SharedTooltipTrigger
                label={detail}
                render={<div className="truncate text-muted-foreground" />}
              >
                {detail}
              </SharedTooltipTrigger>
              <div className="text-muted-foreground">
                {gt`Applies to all threads on this environment.`}
              </div>
            </div>
            {selection ? (
              <ComposerControl
                size="xs"
                disabled={!canWrite}
                onClick={() => {
                  save(null);
                  back();
                }}
              >
                <RotateCcwIcon aria-hidden />
                {threadLabel}
              </ComposerControl>
            ) : null}
          </div>
          <div className="flex h-86.5 min-h-0">
            <ModelPickerContent
              docked="full"
              searchInputRef={searchRef}
              environmentId={environmentId}
              activeInstanceId={shown.instanceId}
              model={selection?.model ?? ""}
              lockedProvider={null}
              instanceEntries={planners}
              modelOptionsByInstance={modelOptionsByInstance}
              {...(keybindings ? { keybindings } : {})}
              terminalOpen={terminalOpen}
              onRequestClose={back}
              getModelDisabledReason={() => (canWrite ? null : gt`Model picker is disabled`)}
              onInstanceModelChange={(instanceId, slug) => {
                save(pickModelSelection(selection, instanceId, slug));
                back();
              }}
            />
          </div>
        </div>
      ) : null}
    </>
  );
}
