import {
  accountInstanceId,
  type AccountId,
  type CreditBalance,
  type EnvironmentId,
} from "@noli/contracts";
import { useAtomValue } from "@effect/atom-react";
import { collectLimitAccounts } from "@noli/shared/usageLimits";
import { useGT, useLocale, useMessages } from "gt-react";

import { useNowMinute } from "../hooks/useNowMinute";
import { providerClients } from "../components/settings/providerDriverMeta";
import { SettingsRow } from "../components/settings/settingsLayout";
import { providersIgnoringCheckedAtAtom } from "../state/server";
import { formatRelativeTimeLabel } from "../timestampFormat";

const STALE_AFTER_MS = 60 * 60 * 1000;

function formatAmount(value: number, unit: string, locale: string): string {
  // Codex reports plain credits; Claude names an ISO 4217 currency.
  if (/^[A-Z]{3}$/.test(unit)) {
    return new Intl.NumberFormat(locale, { style: "currency", currency: unit }).format(value);
  }
  return `${new Intl.NumberFormat(locale, { maximumFractionDigits: 2 }).format(value)} ${unit}`;
}

/** Provider-reported credit amounts; a field the provider did not report is left out, never shown as zero. */
export function CreditBalances({
  credits,
  now,
}: {
  readonly credits: ReadonlyArray<CreditBalance>;
  readonly now: number;
}) {
  const gt = useGT();
  const m = useMessages();
  const locale = useLocale();
  return (
    <ul className="flex flex-col gap-1 text-xs">
      {credits.map((credit) => {
        const amount = (value: number) => formatAmount(value, credit.unit, locale);
        const observedMs = Date.parse(credit.observedAt);
        const ago = formatRelativeTimeLabel(credit.observedAt, now, m);
        const reported = Number.isNaN(observedMs)
          ? gt`Time not reported`
          : now - observedMs > STALE_AFTER_MS
            ? gt`Stale · last reported ${{ ago }}`
            : gt`Reported ${{ ago }}`;
        const facts = [
          credit.unlimited === true
            ? gt`Unlimited`
            : credit.balance !== undefined
              ? gt`${{ amount: amount(credit.balance) }} remaining`
              : null,
          credit.used !== undefined ? gt`Used ${{ amount: amount(credit.used) }}` : null,
          credit.limit !== undefined ? gt`Limit ${{ amount: amount(credit.limit) }}` : null,
        ].filter((fact) => fact !== null);
        return (
          <li
            key={`${credit.label}:${credit.unit}`}
            className="flex flex-wrap items-baseline gap-x-3 gap-y-0.5"
          >
            <span className="text-muted-foreground">{credit.label}</span>
            {credit.enabled === false ? (
              <span className="font-medium text-foreground">{gt`Disabled`}</span>
            ) : null}
            {facts.length > 0 ? (
              facts.map((fact) => (
                <span key={fact} className="font-medium text-foreground tabular-nums">
                  {fact}
                </span>
              ))
            ) : credit.enabled === false ? null : (
              <span className="text-muted-foreground">{gt`Amount not reported`}</span>
            )}
            <span className="ms-auto text-muted-foreground">{reported}</span>
          </li>
        );
      })}
    </ul>
  );
}

/** The account's credits in its settings, from the provider instance the account projects to. */
export function AccountCreditsRow({
  environmentId,
  accountId,
}: {
  readonly environmentId: EnvironmentId;
  readonly accountId: AccountId;
}) {
  const gt = useGT();
  const instanceId = accountInstanceId(accountId);
  const credits = useAtomValue(providersIgnoringCheckedAtAtom(environmentId)).find(
    (provider) => provider.instanceId === instanceId,
  )?.usageLimits?.credits;
  const minute = useNowMinute();
  if (!credits || credits.length === 0) return null;
  return (
    <SettingsRow title={gt`Provider credits`}>
      <CreditBalances credits={credits} now={Date.parse(`${minute}Z`)} />
    </SettingsRow>
  );
}

/** Credit balances of every account the usage page shows, one row per account across environments. */
export function UsageCredits({
  presentations,
  now,
}: {
  readonly presentations: Parameters<typeof collectLimitAccounts>[0];
  readonly now: number;
}) {
  const gt = useGT();
  const accounts = collectLimitAccounts(presentations).flatMap((account) =>
    account.limits.credits && account.limits.credits.length > 0
      ? [{ account, credits: account.limits.credits }]
      : [],
  );
  if (accounts.length === 0) return null;
  return (
    <section className="flex flex-col gap-3" aria-labelledby="usage-credits-heading">
      <h2 id="usage-credits-heading" className="text-sm font-medium text-foreground">
        {gt`Provider credits`}
      </h2>
      {accounts.map(({ account, credits }) => (
        <div key={account.key} className="flex flex-col gap-1">
          <span className="text-sm text-foreground">
            {account.displayName ?? providerClients.get(account.driver)?.label ?? account.driver}
          </span>
          <CreditBalances credits={credits} now={now} />
        </div>
      ))}
    </section>
  );
}
