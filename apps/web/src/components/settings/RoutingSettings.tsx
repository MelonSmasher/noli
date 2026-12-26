import {
  ANY_ACCOUNT_DRIVERS,
  type AccountRecord,
  AccountSchedule,
  accountDriverKind,
  accountScheduleFor,
  type EnvironmentId,
  type ModelSelection,
  PREWALK_PLANNER_DRIVERS,
  PROVIDER_DISPLAY_NAMES,
  resolveRoutingRole,
  type RoutingPolicy,
  type RoutingRole,
  ROUTING_ROLES,
  type ServerProvider,
} from "@noli/contracts";
import { pickModelSelection } from "@noli/shared/model";
import { msg, useGT, useMessages } from "gt-react";

import { useEnvironmentSettings, useUpdateEnvironmentSettings } from "../../hooks/useSettings";
import { getCustomModelOptionsByInstance } from "../../modelSelection";
import { providerInstanceEntriesFor } from "../../providerInstances";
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

/** The judge is set in Labs, under Auto effort. */
type SettingsRole = Exclude<RoutingRole, "judge">;
const SETTINGS_ROLES = ROUTING_ROLES.filter((role): role is SettingsRole => role !== "judge");

const ROLES = {
  review: {
    label: msg({ context: "model role" })`Review`,
    description: msg("Reviews work when an agent asks for a review. Not set uses the main model."),
  },
  "council-1": {
    label: msg("Council seat 1"),
    description: msg("Gives one of a council's independent opinions. An empty seat stays empty."),
  },
  "council-2": { label: msg("Council seat 2"), description: null },
  "council-3": { label: msg("Council seat 3"), description: null },
} as const satisfies Record<SettingsRole, unknown>;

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
        {SETTINGS_ROLES.map((role) => (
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
  readonly role: SettingsRole;
  readonly readOnly: boolean;
  readonly selection: ModelSelection | undefined;
  readonly onChange: (selection: ModelSelection | null) => void;
}) {
  const gt = useGT();
  const m = useMessages();
  const settings = useEnvironmentSettings(environmentId);
  // An unset review runs on the main model, which the picker shows; any other unset role shows the
  // default model labelled Not set.
  const inherited =
    resolveRoutingRole(settings.accountRouting, settings.defaultModelSelection, role)?.inherited ===
    true;
  const shown =
    selection ?? settings.defaultModelSelection ?? settings.textGenerationModelSelection;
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
          instanceEntries={providerInstanceEntriesFor(providers, settings, null)}
          modelOptionsByInstance={getCustomModelOptionsByInstance(
            settings,
            providers,
            shown.instanceId,
            shown.model,
          )}
          triggerClassName={SETTINGS_PICKER_TRIGGER_CLASSNAME}
          triggerAriaLabel={gt`${{ role: label }} model`}
          {...(selection === undefined && !inherited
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
