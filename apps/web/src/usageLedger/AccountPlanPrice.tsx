import { useAtomValue } from "@effect/atom-react";
import { type AccountRecord, AccountSignInKind, type EnvironmentId } from "@noli/contracts";
import * as Schema from "effect/Schema";
import { useGT } from "gt-react";

import { commitNumberFieldOnEnter } from "../components/settings/commitNumberFieldOnEnter";
import { SettingsRow } from "../components/settings/settingsLayout";
import { NumberField, NumberFieldGroup, NumberFieldInput } from "../components/ui/number-field";
import { useEnvironmentSettings } from "../hooks/useSettings";
import { serverEnvironment } from "../state/server";
import { useAtomCommand } from "../state/use-atom-command";

const USD = { style: "currency", currency: "USD" } as const;
const isSubscriptionKind = Schema.is(AccountSignInKind);

/** The plan price the Ledger compares a subscription account's API value with. */
export function AccountPlanPriceRow({
  environmentId,
  account,
  readOnly,
}: {
  readonly environmentId: EnvironmentId;
  readonly account: AccountRecord;
  readonly readOnly: boolean;
}) {
  const gt = useGT();
  const price = useEnvironmentSettings(
    environmentId,
    (settings) => settings.accountPlanPrices[account.id] ?? null,
  );
  const canWrite =
    useAtomValue(serverEnvironment.updateSettings.permissionAtom(environmentId)) && !readOnly;
  const updateSettings = useAtomCommand(serverEnvironment.updateSettings, {
    label: "save monthly plan price",
  });
  if (!isSubscriptionKind(account.kind)) return null;
  const commit = (value: number | null) => {
    const next = value === null || value <= 0 ? null : value;
    if (next === price) return;
    void updateSettings({
      environmentId,
      input: { patch: { accountPlanPrices: { [account.id]: next } } },
    });
  };
  return (
    <SettingsRow
      inert={!canWrite}
      aria-disabled={!canWrite || undefined}
      className={!canWrite ? "opacity-50 select-none" : undefined}
      settingKeys={["accountPlanPrices"]}
      title={gt`Monthly plan price`}
      description={gt`What this plan costs each month. The Ledger compares it with what the account's turns would cost at API prices. Leave empty to skip.`}
      control={
        <NumberField
          value={price}
          min={0}
          format={USD}
          size="sm"
          className="w-28"
          onValueCommitted={commit}
        >
          <NumberFieldGroup>
            <NumberFieldInput
              aria-label={gt`Monthly plan price`}
              onKeyDown={commitNumberFieldOnEnter}
            />
          </NumberFieldGroup>
        </NumberField>
      }
    />
  );
}
