import {
  ANY_ACCOUNT_DRIVERS,
  type AccountRecord,
  AccountSchedule,
  accountDriverKind,
  accountScheduleFor,
  type EnvironmentId,
  type ModelSelection,
  PROVIDER_DISPLAY_NAMES,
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
      "Reviews work when an agent asks for a review. Not set means no review model.",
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

  return (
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
  // other roles start coding agents, and an unset one shows the default model.
  const judge = role === "judge";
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
          {...(selection === undefined && !judge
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
