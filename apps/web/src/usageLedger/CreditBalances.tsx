import {
  accountInstanceId,
  type AccountId,
  type CreditBalance,
  type EnvironmentId,
} from "@noli/contracts";
import { useAtomValue } from "@effect/atom-react";
import { useGT, useLocale, useMessages } from "gt-react";

import { usageLimitDisplayPercent } from "@noli/shared/usageLimits";
import { CircleSlashIcon, ClockIcon, CoinsIcon } from "lucide-react";
import { useClientSettings } from "../hooks/useSettings";
import { BrailleMeter, useFitCells } from "../components/motion/BrailleMeter";
import { Popover, PopoverTrigger, PopoverPopup } from "../components/ui/popover";
import { Badge } from "../components/ui/badge";
import { useNowMinute } from "../hooks/useNowMinute";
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

function CreditIndicator({
  credit,
  amount,
  details,
  stale,
  displayLabel,
}: {
  readonly credit: CreditBalance;
  readonly amount: (value: number) => string;
  readonly details: string;
  readonly stale: boolean;
  readonly displayLabel: string | undefined;
}) {
  const showUsed = useClientSettings((settings) => settings.usageLimitsShowUsed);
  const [fitRef, cells] = useFitCells();
  const { used, limit, balance, unlimited } = credit;
  const disabled = credit.enabled === false;
  const capped = !unlimited && used !== undefined && limit !== undefined && limit > 0;
  const percent =
    capped && !disabled
      ? usageLimitDisplayPercent(100 - Math.min(100, Math.round((100 * used) / limit)), showUsed)
      : null;
  const gt = useGT();
  const reading = () => {
    if (disabled) return null;
    if (unlimited) return "∞";
    if (percent !== null)
      return showUsed ? gt`${{ used: percent }}% used` : gt`${{ remaining: percent }}% left`;
    if (balance !== undefined) return amount(balance);
    if (used !== undefined) return gt`Used ${{ amount: amount(used) }}`;
    if (limit !== undefined) return gt`Limit ${{ amount: amount(limit) }}`;
    return "–";
  };
  const value = reading();
  return (
    <Popover>
      <PopoverTrigger
        openOnHover
        render={
          <button
            type="button"
            aria-label={percent === null ? details : `${value} · ${details}`}
            className="flex min-h-7 w-full cursor-pointer flex-col justify-center gap-1.5 rounded-sm p-1 text-start font-chrome text-xs tabular-nums hover:bg-muted focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
          />
        }
      >
        {displayLabel && <span className="font-sans text-muted-foreground">{displayLabel}</span>}
        <span className="flex w-full flex-wrap items-center gap-1.5">
          {disabled ? (
            <CircleSlashIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
          ) : balance !== undefined && !unlimited && percent === null ? (
            <CoinsIcon aria-hidden className="size-4 shrink-0 text-info" />
          ) : null}
          {value !== null && <span className="text-sm font-semibold text-foreground">{value}</span>}
          {stale && (
            <ClockIcon aria-hidden className="ms-auto size-4 shrink-0 text-warning-foreground" />
          )}
        </span>
        {percent !== null && (
          <span ref={fitRef} className="flex h-3 w-full">
            <BrailleMeter value={percent} cells={cells} className="h-full w-auto" />
          </span>
        )}
      </PopoverTrigger>
      <PopoverPopup side="top" padding="compact" aria-label={credit.label}>
        <span className="text-xs">{details}</span>
      </PopoverPopup>
    </Popover>
  );
}

/** Provider-reported credit amounts; a field the provider did not report is left out, never shown as zero. */
export function CreditBalances({
  credits,
  now,
  inTable = false,
  sharedLabel,
}: {
  readonly credits: ReadonlyArray<CreditBalance>;
  readonly now: number;
  readonly inTable?: boolean;
  readonly sharedLabel?: string | undefined;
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
        if (inTable) {
          const label = credits.some(
            (other) => other.label === credit.label && other.unit !== credit.unit,
          )
            ? `${credit.label} · ${credit.unit}`
            : credit.label;
          const details = [
            label,
            credit.enabled === false ? gt`Disabled` : null,
            ...facts,
            !facts.length && credit.enabled !== false ? gt`Amount not reported` : null,
            reported,
          ]
            .filter(Boolean)
            .join(" · ");
          return (
            <li key={`${credit.label}:${credit.unit}`} className="-mx-1">
              <CreditIndicator
                credit={credit}
                amount={amount}
                details={details}
                stale={now - observedMs > STALE_AFTER_MS}
                displayLabel={label === sharedLabel ? undefined : label}
              />
            </li>
          );
        }
        return (
          <li
            key={`${credit.label}:${credit.unit}`}
            className="flex flex-wrap items-center gap-x-3 gap-y-1.5"
          >
            <span className="text-muted-foreground">{credit.label}</span>
            {credit.enabled === false ? <Badge variant="secondary">{gt`Disabled`}</Badge> : null}
            {facts.length > 0 ? (
              facts.map((fact) => (
                <span key={fact} className="font-chrome font-medium text-foreground tabular-nums">
                  {fact}
                </span>
              ))
            ) : credit.enabled === false ? null : (
              <span className="text-muted-foreground">{gt`Amount not reported`}</span>
            )}
            <span className="ms-auto text-end font-chrome text-muted-foreground">{reported}</span>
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
