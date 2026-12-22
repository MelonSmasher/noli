import {
  AutoEffortCap,
  type AutoEffortPolicy,
  AutoPrewalkMode,
  type EnvironmentId,
  type ModelSelection,
  type RoutingPolicy,
} from "@noli/contracts";
import { pickModelSelection } from "@noli/shared/model";
import { msg, useGT, useMessages } from "gt-react";

import { getTextGenerationModelOptionsByInstance } from "../../modelSelection";
import { useEnvironmentProviders } from "../../state/environments";
import { useTextGenerationTargets } from "../../textGenerators";
import { ProviderModelPicker } from "../chat/ProviderModelPicker";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Switch } from "../ui/switch";
import { ScopedSwitch } from "./ScopedSwitch";
import {
  SETTINGS_PICKER_TRIGGER_CLASSNAME,
  SettingResetButton,
  SettingsRow,
} from "./settingsLayout";
import { useSettingsScope } from "./SettingsScopeContext";
import { useSearchableSetting } from "./settingsSearch";
import {
  useScopedSettings,
  useScopedSettingsMixed,
  useUpdateScopedSettings,
} from "./useScopedSettings";

const AUTO_EFFORT_CAPS = {
  low: msg({ context: "reasoning level" })`Low`,
  medium: msg({ context: "reasoning level" })`Medium`,
  high: msg({ context: "reasoning level" })`High`,
  xhigh: msg({ context: "reasoning level" })`Extra High`,
  max: msg({ context: "reasoning level" })`Max`,
} as const satisfies Record<AutoEffortCap, unknown>;

const isAutoEffortCap = (value: unknown): value is AutoEffortCap =>
  AutoEffortCap.literals.some((cap) => cap === value);

const AUTO_PREWALK_MODES = {
  off: msg({ context: "automatic prewalk mode" })`Off`,
  suggest: msg({ context: "automatic prewalk mode" })`Suggest`,
  on: msg({ context: "automatic prewalk mode" })`On`,
} as const satisfies Record<AutoPrewalkMode, unknown>;

const isAutoPrewalkMode = (value: unknown): value is AutoPrewalkMode =>
  AutoPrewalkMode.literals.some((mode) => mode === value);

const NESTED_ROW = "px-0 py-2 sm:px-0";

/** The Labs switch for Auto effort, with everything the effort judge does under it. */
export function AutoEffortRow() {
  const searchableSetting = useSearchableSetting();
  const settings = useScopedSettings();
  const updateSettings = useUpdateScopedSettings();
  const { target } = useSettingsScope();
  const gt = useGT();
  return (
    <SettingsRow
      serverScoped
      {...searchableSetting("auto-effort")}
      settingKeys={["autoEffortEnabled"]}
      description={gt`Adds Auto effort to a model's effort levels. A small judge model reads each new task you write and picks the level. While off, threads on Auto effort use their model's default level.`}
      control={
        <ScopedSwitch
          settingKeys={["autoEffortEnabled"]}
          checked={settings.autoEffortEnabled}
          onCheckedChange={(checked) => updateSettings({ autoEffortEnabled: Boolean(checked) })}
          aria-label={gt`Auto effort`}
        />
      }
    >
      {settings.autoEffortEnabled && target ? (
        <div className="mt-2 mb-2 border-l-2 border-border/60 ps-3">
          <AutoEffortDetails environmentId={target.environmentId} />
        </div>
      ) : null}
    </SettingsRow>
  );
}

function AutoEffortDetails({ environmentId }: { readonly environmentId: EnvironmentId }) {
  const gt = useGT();
  const m = useMessages();
  const policy = useScopedSettings((settings) => settings.accountRouting);
  // One save replaces a machine's whole routing policy, so machines that differ are edited alone.
  const mixed = useScopedSettingsMixed(["accountRouting"]);
  const updateSettings = useUpdateScopedSettings();
  const updatePolicy = (next: Partial<RoutingPolicy>) =>
    updateSettings({ accountRouting: { ...policy, ...next } });
  const updateAutoEffort = (next: Partial<AutoEffortPolicy>) =>
    updatePolicy({ autoEffort: { ...policy.autoEffort, ...next } });

  if (mixed) {
    return (
      <p className="py-2 text-muted-foreground text-xs">
        {gt`Routing settings differ between these machines. Select one machine to change how Auto effort works there.`}
      </p>
    );
  }
  return (
    <>
      <SettingsRow
        serverScoped
        className={NESTED_ROW}
        settingKeys={["accountRouting"]}
        mixed={false}
        title={gt`Use as default effort`}
        description={gt`New threads start on Auto effort instead of the level saved with their model.`}
        control={
          <Switch
            checked={policy.autoEffort.forNewThreads}
            onCheckedChange={(forNewThreads) => updateAutoEffort({ forNewThreads })}
            aria-label={gt`Use Auto effort as the default effort`}
          />
        }
      />
      <SettingsRow
        serverScoped
        className={NESTED_ROW}
        settingKeys={["accountRouting"]}
        mixed={false}
        title={gt`Highest automatic effort`}
        description={gt`Auto effort never chooses a level above this.`}
        control={
          <Select
            value={policy.autoEffort.maxEffort}
            onValueChange={(value) => {
              if (isAutoEffortCap(value)) updateAutoEffort({ maxEffort: value });
            }}
          >
            <SelectTrigger
              size="sm"
              className="w-full sm:w-48"
              aria-label={gt`Highest automatic effort`}
            >
              <SelectValue>
                {(value: string | null) =>
                  isAutoEffortCap(value) ? m(AUTO_EFFORT_CAPS[value]) : null
                }
              </SelectValue>
            </SelectTrigger>
            <SelectPopup align="end" alignItemWithTrigger={false}>
              {AutoEffortCap.literals.map((cap) => (
                <SelectItem key={cap} hideIndicator value={cap}>
                  {m(AUTO_EFFORT_CAPS[cap])}
                </SelectItem>
              ))}
            </SelectPopup>
          </Select>
        }
      />
      <JudgeModelRow
        environmentId={environmentId}
        title={gt`Judge model`}
        description={gt`Rates each new task. Follows the text generation model until you choose one.`}
        clearLabel={gt`Clear the judge model`}
        selection={policy.roles.judge}
        onChange={(judge) => {
          const { judge: _judge, ...roles } = policy.roles;
          updatePolicy({ roles: judge === null ? roles : { ...roles, judge } });
        }}
      />
      <JudgeModelRow
        environmentId={environmentId}
        title={gt`Judge fallback model`}
        description={gt`Asked when the judge model can't answer or is slow. A fast model from another provider works best.`}
        clearLabel={gt`Clear the judge fallback model`}
        unsetLabel={gt({ context: "no model chosen for a role" })`Not set`}
        selection={policy.autoEffort.judgeFallback}
        onChange={(judgeFallback) => {
          const { judgeFallback: _judgeFallback, ...autoEffort } = policy.autoEffort;
          updatePolicy({
            autoEffort: judgeFallback === null ? autoEffort : { ...autoEffort, judgeFallback },
          });
        }}
      />
      <SettingsRow
        serverScoped
        className={NESTED_ROW}
        settingKeys={["accountRouting"]}
        mixed={false}
        title={gt`Automatic prewalk`}
        description={gt`Lets the judge decide when a new task should plan first. Suggest offers Plan first in the composer. On plans first when the judge is fairly sure, restarting on the planning model if it differs. Never for your own model or effort choice, or Antigravity.`}
        control={
          <Select
            value={policy.prewalk.auto}
            onValueChange={(value) => {
              if (isAutoPrewalkMode(value)) {
                updatePolicy({ prewalk: { ...policy.prewalk, auto: value } });
              }
            }}
          >
            <SelectTrigger size="sm" className="w-full sm:w-48" aria-label={gt`Automatic prewalk`}>
              <SelectValue>
                {(value: string | null) =>
                  isAutoPrewalkMode(value) ? m(AUTO_PREWALK_MODES[value]) : null
                }
              </SelectValue>
            </SelectTrigger>
            <SelectPopup align="end" alignItemWithTrigger={false}>
              {AutoPrewalkMode.literals.map((mode) => (
                <SelectItem key={mode} hideIndicator value={mode}>
                  {m(AUTO_PREWALK_MODES[mode])}
                </SelectItem>
              ))}
            </SelectPopup>
          </Select>
        }
      />
    </>
  );
}

/** A judge can be any model that generates text, an API-key text generator included. */
function JudgeModelRow({
  environmentId,
  title,
  description,
  clearLabel,
  unsetLabel,
  selection,
  onChange,
}: {
  readonly environmentId: EnvironmentId;
  readonly title: string;
  readonly description: string;
  readonly clearLabel: string;
  /** Shown while unset; without it the picker shows the text generation model it follows. */
  readonly unsetLabel?: string;
  readonly selection: ModelSelection | undefined;
  readonly onChange: (selection: ModelSelection | null) => void;
}) {
  const settings = useScopedSettings();
  const providers = useEnvironmentProviders().get(environmentId) ?? [];
  const shown = selection ?? settings.textGenerationModelSelection;
  const targets = useTextGenerationTargets({
    environmentId,
    settings,
    providers: providers.filter((provider) => provider.supportsTextGeneration !== false),
    projectId: null,
    selections: [shown],
  });
  return (
    <SettingsRow
      serverScoped
      className={NESTED_ROW}
      settingKeys={["accountRouting"]}
      mixed={false}
      title={title}
      description={description}
      resetAction={
        selection === undefined ? null : (
          <SettingResetButton ariaLabel={clearLabel} onClick={() => onChange(null)} />
        )
      }
      control={
        <ProviderModelPicker
          environmentId={environmentId}
          activeInstanceId={shown.instanceId}
          model={shown.model}
          lockedProvider={null}
          instanceEntries={targets.entries}
          modelOptionsByInstance={getTextGenerationModelOptionsByInstance(
            settings,
            targets.providers,
            shown.instanceId,
            shown.model,
          )}
          triggerClassName={SETTINGS_PICKER_TRIGGER_CLASSNAME}
          triggerAriaLabel={title}
          {...(selection === undefined && unsetLabel !== undefined
            ? { triggerLabel: unsetLabel }
            : {})}
          onInstanceModelChange={(instanceId, model) =>
            onChange(pickModelSelection(selection, instanceId, model))
          }
        />
      }
    />
  );
}
