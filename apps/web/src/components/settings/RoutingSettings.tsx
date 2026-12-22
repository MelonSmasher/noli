import { useAtomValue } from "@effect/atom-react";
import {
  ANY_ACCOUNT_DRIVERS,
  type AccountRecord,
  AccountSchedule,
  AutoEffortCap,
  AutoPrewalkMode,
  accountDriverKind,
  accountScheduleFor,
  type EnvironmentId,
  type ModelSelection,
  PREWALK_PLANNER_DRIVERS,
  PROVIDER_DISPLAY_NAMES,
  ProviderDriverKind,
  QUALIFIED_DRIVERS,
  resolveRoutingRole,
  type RoutingPolicy,
  type RoutingRole,
  ROUTING_ROLES,
  type ServerProvider,
} from "@noli/contracts";
import { pickModelSelection } from "@noli/shared/model";
import { msg, useGT, useMessages } from "gt-react";

import { useEnvironmentSettings, useUpdateEnvironmentSettings } from "../../hooks/useSettings";
import {
  getCustomModelOptionsByInstance,
  getTextGenerationModelOptionsByInstance,
} from "../../modelSelection";
import { providerInstanceEntriesFor } from "../../providerInstances";
import { serverEnvironment } from "../../state/server";
import { useTextGenerationTargets } from "../../textGenerators";
import { ProviderModelPicker } from "../chat/ProviderModelPicker";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Switch } from "../ui/switch";
import {
  SETTINGS_PICKER_TRIGGER_CLASSNAME,
  SettingResetButton,
  SettingsRow,
  SettingsSection,
} from "./settingsLayout";
import { useSearchableSetting } from "./settingsSearch";

const AUTO_EFFORT_CAPS = {
  low: msg({ context: "reasoning level" })`Low`,
  medium: msg({ context: "reasoning level" })`Medium`,
  high: msg({ context: "reasoning level" })`High`,
  xhigh: msg({ context: "reasoning level" })`Extra High`,
  max: msg({ context: "reasoning level" })`Max`,
} as const satisfies Record<AutoEffortCap, unknown>;

const AUTO_EFFORT_DRIVERS = QUALIFIED_DRIVERS.map((driver) => ProviderDriverKind.make(driver));

const isAutoEffortCap = (value: unknown): value is AutoEffortCap =>
  AutoEffortCap.literals.some((cap) => cap === value);

const AUTO_PREWALK_MODES = {
  off: msg({ context: "automatic prewalk mode" })`Off`,
  suggest: msg({ context: "automatic prewalk mode" })`Suggest`,
  on: msg({ context: "automatic prewalk mode" })`On`,
} as const satisfies Record<AutoPrewalkMode, unknown>;

const isAutoPrewalkMode = (value: unknown): value is AutoPrewalkMode =>
  AutoPrewalkMode.literals.some((mode) => mode === value);

const SCHEDULES = {
  your_order: {
    label: msg("Your order"),
    description: msg("Uses accounts in your order. Accounts in the same place share turns."),
  },
  one_at_a_time: {
    label: msg("One at a time"),
    description: msg("Uses the first account in your order until it runs out."),
  },
  balanced: {
    label: msg({ context: "account schedule" })`Balanced`,
    description: msg("Spreads turns by each account's weight and remaining usage."),
  },
  expiring_soonest: {
    label: msg("Expiring soonest"),
    description: msg("Uses the allowance that resets soonest first."),
  },
  save_for_later: {
    label: msg("Save for later"),
    description: msg("Pace plan usage until each allowance resets."),
  },
  lowest_cost: {
    label: msg("Lowest cost"),
    description: msg(
      "Uses plan allowances at a pace that lasts until reset, then one API key at a time, in your order.",
    ),
  },
} as const satisfies Record<AccountSchedule, unknown>;

const ROLES = {
  judge: {
    label: msg({ context: "model role" })`Judge`,
    description: msg(
      "Answers quick questions before a turn starts. Follows the text generation model until you choose one.",
    ),
  },
  review: {
    label: msg({ context: "model role" })`Review`,
    description: msg(
      "Reviews work when an agent asks for a review. Not set uses the main model, unless that is Auto.",
    ),
  },
  "council-1": {
    label: msg("Council seat 1"),
    description: msg("Gives one of a council's independent opinions. An empty seat stays empty."),
  },
  "council-2": { label: msg("Council seat 2"), description: null },
  "council-3": { label: msg("Council seat 3"), description: null },
} as const satisfies Record<RoutingRole, unknown>;

const isSchedule = (value: unknown): value is AccountSchedule =>
  AccountSchedule.literals.some((schedule) => schedule === value);

/** How this environment picks among a harness's accounts, and which models do jobs other than turns. */
export function RoutingSettings({
  environmentId,
  providers,
  accounts,
  readOnly,
}: {
  readonly environmentId: EnvironmentId;
  readonly providers: ReadonlyArray<ServerProvider>;
  readonly accounts: ReadonlyArray<AccountRecord>;
  readonly readOnly: boolean;
}) {
  const setting = useSearchableSetting();
  const gt = useGT();
  const m = useMessages();
  const policy = useEnvironmentSettings(environmentId, (settings) => settings.accountRouting);
  const updateSettings = useUpdateEnvironmentSettings(environmentId);
  const updatePolicy = (next: Partial<RoutingPolicy>) =>
    updateSettings({ accountRouting: { ...policy, ...next } });
  const drivers = ANY_ACCOUNT_DRIVERS.filter((driver) =>
    accounts.some((account) => accountDriverKind(account.kind) === driver),
  );
  const autoEffortDrivers = AUTO_EFFORT_DRIVERS.filter((driver) =>
    providers.some((provider) => provider.driver === driver),
  );
  const autoEffortOn = autoEffortDrivers.some((driver) => policy.autoEffort.enabled[driver]);
  const autoModelAvailable =
    useAtomValue(serverEnvironment.configValueAtom(environmentId))?.autoModel === true;

  return (
    <>
      <SettingsSection {...setting("routing")}>
        {drivers.map((driver) => {
          const schedule = accountScheduleFor(policy, driver);
          const provider = PROVIDER_DISPLAY_NAMES[driver] ?? driver;
          return (
            <SettingsRow
              key={driver}
              settingKeys={["accountRouting"]}
              mixed={false}
              title={gt`${{ provider }} accounts`}
              description={m(SCHEDULES[schedule].description)}
              control={
                <Select
                  value={schedule}
                  disabled={readOnly}
                  onValueChange={(value) => {
                    if (isSchedule(value)) {
                      updatePolicy({ schedules: { ...policy.schedules, [driver]: value } });
                    }
                  }}
                >
                  <SelectTrigger
                    size="sm"
                    className="w-full sm:w-48"
                    aria-label={gt`How ${{ provider }} picks an account`}
                  >
                    <SelectValue>
                      {(value: string | null) =>
                        isSchedule(value) ? m(SCHEDULES[value].label) : null
                      }
                    </SelectValue>
                  </SelectTrigger>
                  <SelectPopup align="end" alignItemWithTrigger={false}>
                    {AccountSchedule.literals.map((option) => (
                      <SelectItem key={option} hideIndicator value={option}>
                        {m(SCHEDULES[option].label)}
                      </SelectItem>
                    ))}
                  </SelectPopup>
                </Select>
              }
            />
          );
        })}
        <SettingsRow
          settingKeys={["accountRouting"]}
          mixed={false}
          title={gt`API-key fallback`}
          description={gt`When every subscription that can serve a model is out, continue on an API key, which is billed by use.`}
          control={
            <Switch
              checked={policy.apiKeyFallback}
              disabled={readOnly}
              onCheckedChange={(apiKeyFallback) => updatePolicy({ apiKeyFallback })}
              aria-label={gt`API-key fallback`}
            />
          }
        />
        {ROUTING_ROLES.map((role) => (
          <RoleRow
            key={role}
            environmentId={environmentId}
            providers={providers}
            role={role}
            readOnly={readOnly}
            selection={policy.roles[role]}
            onChange={(selection) => {
              const roles = { ...policy.roles };
              if (selection === null) delete roles[role];
              else roles[role] = selection;
              updatePolicy({ roles });
            }}
          />
        ))}
      </SettingsSection>
      <SettingsSection
        title={gt`Prewalk`}
        description={gt`Plan first plans a turn on one model, then implements the plan on another.`}
      >
        <PrewalkModelRow
          environmentId={environmentId}
          providers={providers}
          side="from"
          readOnly={readOnly}
          selection={policy.prewalk.from}
          onChange={(from) =>
            updatePolicy({
              prewalk: {
                auto: policy.prewalk.auto,
                ...(policy.prewalk.into === undefined ? {} : { into: policy.prewalk.into }),
                ...(from === null ? {} : { from }),
              },
            })
          }
        />
        <PrewalkModelRow
          environmentId={environmentId}
          providers={providers}
          side="into"
          readOnly={readOnly}
          selection={policy.prewalk.into}
          onChange={(into) =>
            updatePolicy({
              prewalk: {
                auto: policy.prewalk.auto,
                ...(policy.prewalk.from === undefined ? {} : { from: policy.prewalk.from }),
                ...(into === null ? {} : { into }),
              },
            })
          }
        />
        <SettingsRow
          settingKeys={["accountRouting"]}
          mixed={false}
          title={gt({ context: "automatic prewalk" })`Automatic`}
          description={gt`Lets the effort judge decide when a new task should plan first. Suggest offers Plan first in the composer. On plans first when the judge is fairly sure, restarting on the planning model if it differs. Never for your own model or effort choice, Auto model, or Antigravity.`}
          control={
            <Select
              value={policy.prewalk.auto}
              disabled={readOnly}
              onValueChange={(value) => {
                if (isAutoPrewalkMode(value)) {
                  updatePolicy({ prewalk: { ...policy.prewalk, auto: value } });
                }
              }}
            >
              <SelectTrigger
                size="sm"
                className="w-full sm:w-48"
                aria-label={gt`Automatic prewalk`}
              >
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
      </SettingsSection>
      <SettingsSection title={gt`Automatic selection`}>
        {autoEffortDrivers.map((driver) => {
          const provider = PROVIDER_DISPLAY_NAMES[driver] ?? driver;
          return (
            <SettingsRow
              key={driver}
              settingKeys={["accountRouting"]}
              mixed={false}
              title={gt`${{ provider }} auto effort`}
              description={gt`Picks a reasoning level for each new task you write. Off, Auto uses the model's default level.`}
              control={
                <Switch
                  checked={policy.autoEffort.enabled[driver] === true}
                  disabled={readOnly}
                  onCheckedChange={(enabled) =>
                    updatePolicy({
                      autoEffort: {
                        ...policy.autoEffort,
                        enabled: { ...policy.autoEffort.enabled, [driver]: enabled },
                      },
                    })
                  }
                  aria-label={gt`${{ provider }} auto effort`}
                />
              }
            />
          );
        })}
        <SettingsRow
          settingKeys={["accountRouting"]}
          mixed={false}
          title={gt`Highest automatic effort`}
          description={gt`Auto effort never chooses a level above this.`}
          control={
            <Select
              value={policy.autoEffort.maxEffort}
              disabled={readOnly || !autoEffortOn}
              onValueChange={(value) => {
                if (isAutoEffortCap(value)) {
                  updatePolicy({ autoEffort: { ...policy.autoEffort, maxEffort: value } });
                }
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
        {autoModelAvailable ? (
          <SettingsRow
            settingKeys={["accountRouting"]}
            mixed={false}
            title={gt`Auto for new threads`}
            description={gt`New threads start on Auto, which chooses a model and effort for the first task.`}
            control={
              <Switch
                checked={policy.autoModel.forNewThreads}
                disabled={readOnly}
                onCheckedChange={(forNewThreads) =>
                  updatePolicy({ autoModel: { ...policy.autoModel, forNewThreads } })
                }
                aria-label={gt`Auto for new threads`}
              />
            }
          />
        ) : null}
      </SettingsSection>
    </>
  );
}

/** Where a prewalk plans (`from`) or implements (`into`); unset means the thread's own model. */
function PrewalkModelRow({
  environmentId,
  providers,
  side,
  readOnly,
  selection,
  onChange,
}: {
  readonly environmentId: EnvironmentId;
  readonly providers: ReadonlyArray<ServerProvider>;
  readonly side: "from" | "into";
  readonly readOnly: boolean;
  readonly selection: ModelSelection | undefined;
  readonly onChange: (selection: ModelSelection | null) => void;
}) {
  const gt = useGT();
  const settings = useEnvironmentSettings(environmentId);
  // Only Claude and Codex have a plan mode, so only they can plan.
  const offered =
    side === "from"
      ? providers.filter((provider) => PREWALK_PLANNER_DRIVERS.includes(provider.driver))
      : providers;
  const shown =
    selection ?? settings.defaultModelSelection ?? settings.textGenerationModelSelection;
  const title = side === "from" ? gt`Plan on` : gt`Implement on`;
  return (
    <SettingsRow
      settingKeys={["accountRouting"]}
      mixed={false}
      title={title}
      description={
        side === "from"
          ? gt`The model that writes the plan. Not set means the thread's model.`
          : gt`The model that implements the plan. Not set means the thread's model.`
      }
      resetAction={
        selection !== undefined && !readOnly ? (
          <SettingResetButton
            ariaLabel={gt`Clear the ${{ role: title }} model`}
            onClick={() => onChange(null)}
          />
        ) : null
      }
      control={
        <ProviderModelPicker
          environmentId={environmentId}
          activeInstanceId={shown.instanceId}
          model={shown.model}
          lockedProvider={null}
          disabled={readOnly}
          instanceEntries={providerInstanceEntriesFor(offered, settings, null)}
          modelOptionsByInstance={getCustomModelOptionsByInstance(
            settings,
            offered,
            shown.instanceId,
            shown.model,
          )}
          triggerClassName={SETTINGS_PICKER_TRIGGER_CLASSNAME}
          triggerAriaLabel={gt`${{ role: title }} model`}
          {...(selection === undefined
            ? { triggerLabel: gt({ context: "prewalk side follows the thread" })`Thread's model` }
            : {})}
          onInstanceModelChange={(instanceId, model) =>
            onChange(pickModelSelection(selection, instanceId, model))
          }
        />
      }
    />
  );
}

function RoleRow({
  environmentId,
  providers,
  role,
  readOnly,
  selection,
  onChange,
}: {
  readonly environmentId: EnvironmentId;
  readonly providers: ReadonlyArray<ServerProvider>;
  readonly role: RoutingRole;
  readonly readOnly: boolean;
  readonly selection: ModelSelection | undefined;
  readonly onChange: (selection: ModelSelection | null) => void;
}) {
  const gt = useGT();
  const m = useMessages();
  const settings = useEnvironmentSettings(environmentId);
  // The judge can run on a text generator and follows the text generation model until set; the
  // other roles start coding agents. An unset review runs on the main model, which the picker
  // shows; any other unset role shows the default model labelled Not set.
  const judge = role === "judge";
  const inherited =
    resolveRoutingRole(settings.accountRouting, settings.defaultModelSelection, role)?.inherited ===
    true;
  const shown =
    selection ??
    (judge
      ? settings.textGenerationModelSelection
      : (settings.defaultModelSelection ?? settings.textGenerationModelSelection));
  const textTargets = useTextGenerationTargets({
    environmentId,
    settings,
    providers: providers.filter((provider) => provider.supportsTextGeneration !== false),
    projectId: null,
    selections: [shown],
  });
  const label = m(ROLES[role].label);
  const description = ROLES[role].description;
  return (
    <SettingsRow
      settingKeys={["accountRouting"]}
      mixed={false}
      title={label}
      {...(description === null ? {} : { description: m(description) })}
      resetAction={
        selection !== undefined && !readOnly ? (
          <SettingResetButton
            ariaLabel={gt`Clear the ${{ role: label }} model`}
            onClick={() => onChange(null)}
          />
        ) : null
      }
      control={
        <ProviderModelPicker
          environmentId={environmentId}
          activeInstanceId={shown.instanceId}
          model={shown.model}
          lockedProvider={null}
          disabled={readOnly}
          instanceEntries={
            judge ? textTargets.entries : providerInstanceEntriesFor(providers, settings, null)
          }
          modelOptionsByInstance={
            judge
              ? getTextGenerationModelOptionsByInstance(
                  settings,
                  textTargets.providers,
                  shown.instanceId,
                  shown.model,
                )
              : getCustomModelOptionsByInstance(settings, providers, shown.instanceId, shown.model)
          }
          triggerClassName={SETTINGS_PICKER_TRIGGER_CLASSNAME}
          triggerAriaLabel={gt`${{ role: label }} model`}
          {...(selection === undefined && !judge && !inherited
            ? { triggerLabel: gt({ context: "no model chosen for a role" })`Not set` }
            : {})}
          onInstanceModelChange={(instanceId, model) =>
            onChange(pickModelSelection(selection, instanceId, model))
          }
        />
      }
    />
  );
}
