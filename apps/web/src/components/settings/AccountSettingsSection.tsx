import { useAtomValue } from "@effect/atom-react";
import {
  isAccountApiKeyKind,
  type AccountRecord,
  type AccountRenewer,
  type AccountState,
  type EnvironmentId,
} from "@noli/contracts";
import { AsyncResult } from "effect/reactivity";
import { useGT } from "gt-react";
import type { ReactNode } from "react";

import { accounts } from "../../state/accounts";
import { useAtomCommand } from "../../state/use-atom-command";
import { NumberField, NumberFieldGroup, NumberFieldInput } from "../ui/number-field";
import { Switch } from "../ui/switch";
import { commitNumberFieldOnEnter } from "./commitNumberFieldOnEnter";
import { SettingsRow, SettingsSection } from "./settingsLayout";
import { AccountCreditsRow } from "../../usageLedger/CreditBalances";
import { AccountPlanPriceRow } from "../../usageLedger/AccountPlanPrice";

const NO_GROUPING = { useGrouping: false } as const;

/**
 * "Renewed by …": the machine holding the account's refresh lease; null before the server says.
 * When that machine's sign-ins cannot reach this one, says why, so signing in here is not the
 * only way out.
 */
export function useRenewedByLabel(renewer: AccountRenewer | undefined): string | null {
  const gt = useGT();
  if (renewer === undefined) return null;
  if (renewer.kind === "this_machine") return gt`Renewed by this machine`;
  const machine = renewer.name;
  if (renewer.sharing === "off_here") {
    return machine === null
      ? gt`Renewed by another machine, but this machine doesn't share sign-ins with it. Turn on Sign-ins for it in Settings → Environments.`
      : gt`Renewed by ${{ machine }}, but this machine doesn't share sign-ins with it. Turn on Sign-ins for ${{ machine }} in Settings → Environments.`;
  }
  if (renewer.sharing === "off_there") {
    return machine === null
      ? gt`Renewed by another machine that doesn't share sign-ins with this one. Turn on Sign-ins for this machine there.`
      : gt`Renewed by ${{ machine }}, which doesn't share sign-ins with this machine. Turn on Sign-ins for this machine on ${{ machine }}.`;
  }
  return machine === null ? gt`Renewed by another machine` : gt`Renewed by ${{ machine }}`;
}

/**
 * What the account list holds about one account: its state, identity, sign-in, and how the router
 * weighs it.
 */
export function AccountSettingsSection({
  environmentId,
  account,
  readOnly,
  signIn,
}: {
  readonly environmentId: EnvironmentId;
  readonly account: AccountRecord;
  readonly readOnly: boolean;
  /** The account's only sign-in entry point, under its status. */
  readonly signIn?: ReactNode;
}) {
  const gt = useGT();
  const canManage = useAtomValue(accounts.update.permissionAtom(environmentId)) && !readOnly;
  const update = useAtomCommand(accounts.update);
  const renewedBy = useRenewedByLabel(
    AsyncResult.getOrElse(useAtomValue(accounts.list({ environmentId, input: {} })), () => null)
      ?.renewers?.[account.id],
  );
  const stateLabels: Record<AccountState, string> = {
    ready: gt({ context: "account state" })`Ready`,
    needs_sign_in: gt({ context: "account state" })`Needs sign-in`,
    disabled: gt({ context: "account state" })`Disabled`,
    withdrawn: gt({ context: "account state" })`Withdrawn`,
  };
  const identity = [account.identity.email, account.identity.plan].filter(Boolean).join(" · ");
  // An API key has nothing to sign in to and no refresh lease to renew.
  const statusDescription = isAccountApiKeyKind(account.kind)
    ? identity || gt`Uses an API key.`
    : [identity || gt`Sign in to see the account and its plan.`, renewedBy]
        .filter(Boolean)
        .join(" · ");
  const save = (patch: Omit<Parameters<typeof update>[0]["input"], "id">) =>
    void update({ environmentId, input: { id: account.id, ...patch } });
  const commitInteger =
    (key: "order" | "weight", min: number, max: number) => (value: number | null) => {
      if (value === null) return;
      const next = Math.min(max, Math.max(min, Math.round(value)));
      if (next !== account[key]) save({ [key]: next });
    };
  // Sign-in has its own permission; only the account's own settings follow the update permission.
  const lockedRow = {
    inert: !canManage,
    "aria-disabled": !canManage || undefined,
    className: !canManage ? "opacity-50 select-none" : undefined,
  };

  return (
    <SettingsSection title={gt({ context: "noun, a signed-in provider account" })`Account`}>
      <SettingsRow
        title={gt`Status`}
        description={statusDescription}
        control={<span className="text-sm text-foreground">{stateLabels[account.state]}</span>}
      />
      {signIn}
      <AccountCreditsRow environmentId={environmentId} accountId={account.id} />
      <SettingsRow
        {...lockedRow}
        title={gt`This machine only`}
        description={gt`Keep this account's sign-in on this machine instead of sharing it with your other machines.`}
        control={
          <Switch
            checked={account.scope === "this_machine"}
            onCheckedChange={(checked) => save({ scope: checked ? "this_machine" : "fleet" })}
            aria-label={gt`This machine only`}
          />
        }
      />
      <SettingsRow
        {...lockedRow}
        title={gt({ context: "position in a list" })`Order`}
        description={gt`Lower numbers are used first.`}
        control={
          <NumberField
            value={account.order}
            min={0}
            format={NO_GROUPING}
            size="sm"
            className="w-20"
            onValueCommitted={commitInteger("order", 0, Number.MAX_SAFE_INTEGER)}
          >
            <NumberFieldGroup>
              <NumberFieldInput
                aria-label={gt`Account order`}
                onKeyDown={commitNumberFieldOnEnter}
              />
            </NumberFieldGroup>
          </NumberField>
        }
      />
      <SettingsRow
        {...lockedRow}
        title={gt`Weight`}
        description={gt`Share of new turns when accounts are balanced, from 1 to 100.`}
        control={
          <NumberField
            value={account.weight}
            min={1}
            max={100}
            format={NO_GROUPING}
            size="sm"
            className="w-20"
            onValueCommitted={commitInteger("weight", 1, 100)}
          >
            <NumberFieldGroup>
              <NumberFieldInput
                aria-label={gt`Account weight`}
                onKeyDown={commitNumberFieldOnEnter}
              />
            </NumberFieldGroup>
          </NumberField>
        }
      />
      <AccountPlanPriceRow environmentId={environmentId} account={account} readOnly={readOnly} />
    </SettingsSection>
  );
}
