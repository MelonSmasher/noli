import {
  CHATGPT_USAGE_URL,
  collectHttpQuotaSources,
  collectLimitAccounts,
  collectLimitPools,
  displayLimitWindows,
  type LimitAccount,
  type LimitPool,
  type LimitPoolMember,
  type LimitPoolWindow,
  paceRemainingPercent,
  remainingPercent,
  resetCountdown,
  usageLimitDisplayPercent,
  type ResetCreditChoice,
} from "@noli/shared/usageLimits";
import type { ServerProviderUsageWindow } from "@noli/contracts";
import { T, Var, useGT, useMessages, plural, part } from "gt-react";
import type { Popover as PopoverPrimitive } from "@base-ui/react/popover";
import { normalizeProviderAccentColor } from "@noli/client-runtime/state/provider-instance-display";
import {
  AlertTriangleIcon,
  ExternalLinkIcon,
  InfoIcon,
  LockIcon,
  RotateCwIcon,
  TicketIcon,
} from "lucide-react";
import {
  createContext,
  Fragment,
  type ReactNode,
  type RefObject,
  use,
  useLayoutEffect,
  useRef,
  useState,
} from "react";

import { CreditBalances } from "../../usageLedger/CreditBalances";
import { ensureLocalApi } from "../../localApi";
import { useClientSettings, usePrimarySettings } from "../../hooks/useSettings";
import { cn } from "../../lib/utils";
import { formatUpcomingTimestamp } from "../../timestampFormat";
import { ProviderInstanceIcon } from "../chat/ProviderInstanceIcon";
import { providerClients } from "../settings/providerDriverMeta";
import { RedactedSensitiveText } from "../settings/RedactedSensitiveText";
import { Button } from "../ui/button";
import { OpenAI } from "../Icons";
import { Alert, AlertTitle } from "../ui/alert";
import { Popover, PopoverCreateHandle, PopoverPopup, PopoverTrigger } from "../ui/popover";
import { BrailleMeter, useFitCells } from "../motion/BrailleMeter";
import { PaceIcon, ResetCreditDialog, useResetCredit } from "./UsageLimits";
import { UsageLimitsLegend } from "./UsageLimitsLegend";
import {
  collectExternalUsageLinks,
  collectLimitNotices,
  cursorUsageWindowDetails,
  formatDuration,
  formatResetsIn,
  resetCreditChoices,
} from "@noli/shared/usageLimitsCopy";

export function accountInitials(email: string): string {
  const [local = "", domain = ""] = email.split("@");
  return `${local[0] ?? ""}${domain[0] ?? ""}`.toUpperCase() || "?";
}

function accountHue(email: string): number {
  let hash = 0;
  for (let index = 0; index < email.length; index += 1) {
    hash = (hash * 31 + email.charCodeAt(index)) | 0;
  }
  return Math.abs(hash) % 360;
}

export function AccountChip({ email }: { readonly email: string }) {
  const hue = accountHue(email);
  const gt = useGT();
  return (
    <span
      role="img"
      aria-label={gt`Account ${{ initials: accountInitials(email) }}`}
      className="inline-flex size-4 shrink-0 items-center justify-center rounded-full text-3xs leading-none font-semibold"
      style={{ backgroundColor: `oklch(0.85 0.08 ${hue})`, color: `oklch(0.35 0.1 ${hue})` }}
    >
      {accountInitials(email)}
    </span>
  );
}

function AccountAvatar({
  account,
  className,
}: {
  readonly account: LimitAccount;
  readonly className?: string;
}) {
  if (account.redeem) {
    return (
      <ProviderInstanceIcon
        standsFor="account"
        driverKind={account.driver}
        displayName={
          account.displayName ??
          providerClients.get(account.driver)?.label ??
          String(account.driver)
        }
        accentColor={account.accentColor}
        showBadge={Boolean(account.displayName)}
        indicatorBackground="var(--popover)"
        className={cn("size-5", className)}
        iconClassName="size-4 text-foreground/80"
      />
    );
  }
  return account.email ? <AccountChip email={account.email} /> : null;
}

function AccountName({
  account,
  className,
}: {
  readonly account: LimitAccount;
  readonly className?: string;
}) {
  if (account.displayName) return <span className={className}>{account.displayName}</span>;
  if (account.email) {
    return (
      <span className={cn("inline-flex min-w-0 items-center", className)}>
        <AccountChip email={account.email} />
      </span>
    );
  }
  return (
    <span className={className}>
      {providerClients.get(account.driver)?.label ?? String(account.driver)}
    </span>
  );
}

function Row({ label, children }: { readonly label: string; readonly children: ReactNode }) {
  return (
    <div className="grid grid-cols-[4.5rem_minmax(0,1fr)] gap-x-3">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="min-w-0 text-foreground tabular-nums">{children}</dd>
    </div>
  );
}

function SegmentPopover({
  account,
  window,
  reset,
  now,
  redeem,
  onRedeem,
}: {
  readonly account: LimitAccount;
  readonly window: LimitPoolMember["window"];
  readonly reset: LimitPoolWindow["resets"][number] | undefined;
  readonly now: number;
  readonly redeem: ReturnType<typeof useResetCredit> | null;
  readonly onRedeem: (choice: ResetCreditChoice) => void;
}) {
  const showUsed = useClientSettings((settings) => settings.usageLimitsShowUsed);
  const timestampFormat = usePrimarySettings((settings) => settings.timestampFormat);
  const gt = useGT();
  const m = useMessages();
  const remaining = remainingPercent(window);
  const displayed = usageLimitDisplayPercent(remaining, showUsed);
  const timeLeft = paceRemainingPercent(window, now);
  const resetsIn = formatResetsIn(window, now, m, "in");
  const where =
    account.environments.length > 0
      ? account.environments.map((environment) => environment.label).join(", ")
      : account.sourceLabel;
  const choices =
    redeem && account.redeem && account.limits.resetCredits?.availableCount
      ? resetCreditChoices(account.limits.resetCredits, account.redeem.input, now, true, m)
      : [];
  return (
    <div className="flex w-72 max-w-[calc(100vw-3rem)] flex-col gap-2.5 text-xs">
      <div className="flex min-w-0 flex-col gap-0.5">
        <span className="flex items-center gap-2 text-sm font-medium text-foreground">
          <AccountAvatar account={account} />
          <span className="truncate">
            {account.displayName ?? providerClients.get(account.driver)?.label ?? account.driver}
          </span>
        </span>
        {account.email ? (
          <RedactedSensitiveText
            value={account.email}
            ariaLabel={gt`Toggle account email visibility`}
            revealTooltip={gt`Click to reveal email`}
            hideTooltip={gt`Click to hide email`}
            className="w-fit"
          />
        ) : null}
      </div>
      <dl className="flex flex-col gap-1 border-t border-border/60 pt-2.5">
        {account.plan ? (
          <Row label={gt({ context: "subscription plan" })`Plan`}>{account.plan}</Row>
        ) : null}
        {where ? (
          <Row
            label={
              account.environments.length > 0
                ? gt`Signed in`
                : gt({ context: "signed in through a source" })`Via`
            }
          >
            {where}
          </Row>
        ) : null}
      </dl>
      <dl className="flex flex-col gap-1 border-t border-border/60 pt-2.5">
        <Row
          label={
            showUsed
              ? gt({ context: "consumed usage" })`Used`
              : gt({ context: "remaining usage" })`Left`
          }
        >
          {displayed}%
        </Row>
        {window.resetsAt ? (
          <Row label={gt({ context: "when the usage window resets" })`Resets`}>
            {formatUpcomingTimestamp(window.resetsAt, timestampFormat, now, undefined, m)}
            {resetsIn ? ` · ${resetsIn}` : ""}
          </Row>
        ) : null}
        {timeLeft !== null ? (
          <Row label={gt`Even pace`}>
            {showUsed
              ? gt`${{ elapsed: usageLimitDisplayPercent(timeLeft, true) }}% used by now`
              : gt`${{ timeLeft }}% left by now`}
          </Row>
        ) : null}
        {reset && reset.restoresPercent > 0 ? (
          <Row label={gt({ context: "a reset credit restores part of the pool" })`Restores`}>
            {gt`+${{ percent: reset.restoresPercent }}% of pool`}
          </Row>
        ) : null}
      </dl>
      {choices.length > 0 && redeem ? (
        <div className="flex flex-col gap-1.5 border-t border-border/60 pt-2.5 text-muted-foreground">
          {choices.map((choice) => (
            <span key={choice.key} className="flex items-center gap-3">
              <span className="tabular-nums">{choice.summary}</span>
              {choice.availableCount > 0 ? (
                <Button
                  size="xs"
                  variant="outline"
                  disabled={redeem.busy || !redeem.canManageProviders}
                  className="ms-auto"
                  onClick={() => onRedeem(choice)}
                >
                  {redeem.busy ? gt`Using…` : choice.actionLabel}
                </Button>
              ) : null}
            </span>
          ))}
        </div>
      ) : null}
    </div>
  );
}

/**
 * Every segment on the page shares one popover, so hovering or clicking another
 * segment moves it instead of opening a second one. The payload is the segment
 * it currently describes.
 */
type SegmentPayload = Omit<Parameters<typeof SegmentPopover>[0], "now" | "onRedeem">;
const SegmentPopoverContext = createContext<ReturnType<
  typeof PopoverCreateHandle<SegmentPayload>
> | null>(null);

function ActiveSegmentPopover({
  handle,
  actions,
  payload,
  pools,
  now,
}: {
  readonly handle: ReturnType<typeof PopoverCreateHandle<SegmentPayload>>;
  readonly actions: RefObject<PopoverPrimitive.Root.Actions | null>;
  readonly payload: SegmentPayload;
  readonly pools: readonly LimitPool[];
  readonly now: number;
}) {
  const available = pools.some((pool) =>
    displayLimitWindows(pool).some((window) =>
      window.members.some(
        (member) =>
          member.account.key === payload.account.key &&
          member.window.id === payload.window.id &&
          member.window.kind === payload.window.kind &&
          Boolean(member.account.redeem) === Boolean(payload.redeem),
      ),
    ),
  );
  // The trigger is gone, so the popup has nothing to anchor to: an exit transition would
  // slide it to the viewport origin. Unmount it outright, which also clears Base UI's
  // active-trigger bookkeeping so the segment can open again when it comes back.
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- closes the popover handle and unmounts the Base UI popup before paint when its trigger is gone
  useLayoutEffect(() => {
    if (available) return;
    handle.close();
    actions.current?.unmount();
  }, [available, handle, actions]);
  return (
    <PopoverPopup side="top" sideOffset={6}>
      <SegmentPopover
        {...payload}
        now={now}
        onRedeem={(choice) => {
          handle.close();
          payload.redeem?.confirm(choice);
        }}
      />
    </PopoverPopup>
  );
}

/** Hovering or focusing a meter picks out its account's column. */
interface ColumnFocus {
  readonly enter: () => void;
  readonly leave: () => void;
}

/**
 * The confirm is a sibling of the popover, not a child: dialogs stack under
 * popovers, and the popover closes as the confirm opens.
 */
function PoolSegment({
  account,
  ...props
}: {
  readonly account: LimitAccount;
  readonly window: LimitPoolMember["window"];
  readonly reset: LimitPoolWindow["resets"][number] | undefined;
  readonly refillPercent: number;
  readonly color: string | undefined;
  readonly now: number;
  readonly focus: ColumnFocus;
}) {
  return account.redeem ? (
    <RedeemableSegment account={account} redeemAt={account.redeem} {...props} />
  ) : (
    <SegmentTriggers account={account} redeem={null} {...props} />
  );
}

function RedeemableSegment({
  redeemAt,
  ...props
}: Omit<Parameters<typeof SegmentTriggers>[0], "redeem"> & {
  readonly redeemAt: NonNullable<LimitAccount["redeem"]>;
}) {
  const redeem = useResetCredit(redeemAt.environmentId);
  const gt = useGT();
  return (
    <>
      <SegmentTriggers redeem={redeem} {...props} />
      <ResetCreditDialog
        open={redeem.confirming}
        onOpenChange={redeem.setConfirming}
        choice={redeem.choice}
        onConfirm={() => void redeem.redeem()}
        disabled={!redeem.canManageProviders}
      />
      {/* The popover closed before the confirm, so progress and the outcome need a home outside it. */}
      {redeem.busy || redeem.status ? (
        <span role="status" className="text-xs text-muted-foreground">
          <AccountName account={props.account} className="font-medium text-foreground" />{" "}
          {redeem.busy ? gt`Using reset credit…` : redeem.status}
        </span>
      ) : null}
    </>
  );
}

function CreditCount({ count }: { readonly count: number }) {
  const gt = useGT();
  if (count === 0) return null;
  return (
    <span className="inline-flex items-center gap-1 font-chrome text-xs font-normal text-muted-foreground tabular-nums">
      <TicketIcon className="size-3.5" aria-hidden />
      <span aria-hidden>{count}</span>
      <span className="sr-only">
        {gt`${plural(
          { count },
          {
            one: part`${{ count }} reset credit banked`,
            other: part`${{ count }} reset credits banked`,
          },
        )}`}
      </span>
    </span>
  );
}

/** Time to the window's reset beside a clock, or the reset's own words once it is due. */
function ResetClock({
  window,
  now,
}: {
  readonly window: ServerProviderUsageWindow;
  readonly now: number;
}) {
  const m = useMessages();
  const countdown = resetCountdown(window, now);
  if (countdown === null) return null;
  return (
    <span className="inline-flex shrink-0 items-center gap-1.5 font-chrome text-xs whitespace-nowrap text-muted-foreground tabular-nums">
      <RotateCwIcon className="size-3.5" aria-hidden />
      {countdown.kind === "in" ? formatDuration(countdown.ms, m) : formatResetsIn(window, now, m)}
    </span>
  );
}

function SegmentTriggers({
  account,
  window,
  reset,
  redeem,
  refillPercent,
  color,
  now,
  focus,
}: SegmentPayload & {
  readonly refillPercent: number;
  readonly color: string | undefined;
  readonly now: number;
  readonly focus: ColumnFocus;
}) {
  const showUsed = useClientSettings((settings) => settings.usageLimitsShowUsed);
  const popover = use(SegmentPopoverContext) ?? undefined;
  const payload: SegmentPayload = { account, window, reset, redeem };
  const remaining = remainingPercent(window);
  const displayed = usageLimitDisplayPercent(remaining, showUsed);
  const timeLeft = paceRemainingPercent(window, now);
  const [fitRef, cells] = useFitCells();
  const m = useMessages();
  const resetsIn = formatResetsIn(window, now, m);
  const credits = account.limits.resetCredits?.availableCount ?? 0;
  const gt = useGT();
  const name =
    account.displayName ?? (account.email ? accountInitials(account.email) : account.driver);
  const segmentLabel = [
    showUsed
      ? gt`${{ name }}: ${{ used: displayed }}% used`
      : gt`${{ name }}: ${{ remaining }}% left`,
    resetsIn,
    timeLeft === null ? null : gt`${{ timeLeft }}% of the window left`,
    credits
      ? gt`${plural(
          { count: credits },
          {
            one: part`${{ count: credits }} reset credit banked`,
            other: part`${{ count: credits }} reset credits banked`,
          },
        )}`
      : null,
  ]
    .filter(Boolean)
    .join(", ");
  // Unlit dots come back at the reset; past what this reset restores they are drawn fainter.
  const refill =
    showUsed || !reset ? undefined : Math.min(100 - remaining, Math.max(0, refillPercent));
  return (
    <PopoverTrigger
      handle={popover}
      payload={payload}
      openOnHover
      render={
        <button
          type="button"
          aria-label={segmentLabel}
          onPointerEnter={focus.enter}
          onPointerLeave={focus.leave}
          onFocus={(event) => {
            focus.enter();
            // The pinned window column would hide a meter tabbed to at the scrolled-away start.
            if (event.currentTarget.matches(":focus-visible"))
              event.currentTarget.scrollIntoView({ inline: "nearest", block: "nearest" });
          }}
          onBlur={focus.leave}
          className="flex w-full min-w-0 cursor-pointer flex-col gap-1.5 rounded-sm text-start"
        />
      }
    >
      <span className="flex min-w-0 flex-wrap items-baseline gap-x-3 gap-y-0.5 @3xl/limits:flex-nowrap">
        <span className="me-auto inline-flex min-w-0 items-center gap-2 @3xl/limits:hidden">
          <AccountName account={account} className="min-w-0 truncate text-sm font-medium" />
          <CreditCount count={credits} />
        </span>
        <span className="shrink-0 font-chrome text-sm font-semibold text-foreground tabular-nums">
          {displayed}%
          {remaining === 0 ? (
            // In the grid the unlit meter already says it; the words would wrap the reset clock.
            <span className="text-xs font-normal @3xl/limits:sr-only">
              {" · "}
              {showUsed ? (
                <T context="a usage window used up, shown as percent used">At limit</T>
              ) : (
                <T context="a usage window with nothing left">Empty</T>
              )}
            </span>
          ) : null}
        </span>
        <span className="inline-flex min-w-18 shrink-0 justify-end @3xl/limits:ms-auto @3xl/limits:min-w-0">
          <ResetClock window={window} now={now} />
        </span>
      </span>
      <span ref={fitRef} className="flex h-3.5 min-w-0">
        <BrailleMeter
          value={displayed}
          cells={cells}
          color={color}
          refill={refill}
          mark={timeLeft === null ? null : usageLimitDisplayPercent(timeLeft, showUsed)}
          markShape="tee"
          className="h-full w-auto"
        />
      </span>
    </PopoverTrigger>
  );
}

const CELL = "flex min-w-0 flex-col justify-center gap-1 py-2 @3xl/limits:px-3";
const ACTIVE = "data-active:bg-card";

function PoolWindowRow({
  pool,
  now,
  label,
  description,
  activeColumn,
  setActiveColumn,
}: {
  readonly pool: LimitPoolWindow;
  readonly now: number;
  readonly label?: string | null | undefined;
  readonly description?: string | undefined;
  readonly activeColumn: number | null;
  readonly setActiveColumn: (column: number | null) => void;
}) {
  const showUsed = useClientSettings((settings) => settings.usageLimitsShowUsed);
  const gt = useGT();
  const m = useMessages();
  const nextRefill = pool.resets.find((reset) => reset.at > now && reset.restoresPercent > 0);
  const restores = new Map(pool.resets.map((reset) => [reset.member.account.key, reset]));
  const refillIn = nextRefill ? formatDuration(nextRefill.at - now, m) : null;
  return (
    <div
      role="row"
      className="flex flex-wrap border-b border-border @3xl/limits:col-span-full @3xl/limits:grid @3xl/limits:min-h-17 @3xl/limits:grid-cols-subgrid"
    >
      <div
        role="rowheader"
        className="flex min-w-0 flex-1 flex-col justify-center gap-0.5 bg-card px-2 py-1.5 @3xl/limits:bg-transparent @3xl/limits:px-3.5"
      >
        {label !== null ? (
          <span className="text-base font-semibold text-foreground @3xl/limits:text-sm">
            {label ?? pool.label}
          </span>
        ) : null}
        {description ? <span className="text-xs text-muted-foreground">{description}</span> : null}
      </div>
      <div
        role="cell"
        className="flex items-center gap-2 bg-card px-2 py-1.5 font-chrome @3xl/limits:bg-transparent @3xl/limits:px-3"
      >
        <span className="text-base font-semibold tracking-tight text-foreground tabular-nums @3xl/limits:text-xl">
          {usageLimitDisplayPercent(pool.remainingPercent, showUsed)}%
          <span className="font-normal @3xl/limits:sr-only">
            {" "}
            {showUsed ? (
              <T context="consumed usage percentage">used</T>
            ) : (
              <T context="remaining usage percentage">left</T>
            )}
          </span>
        </span>
        {pool.pace ? <PaceIcon pace={pool.pace} /> : null}
      </div>
      {pool.columns.map((member, position) => {
        const active = activeColumn === position ? "" : undefined;
        const focus: ColumnFocus = {
          enter: () => setActiveColumn(position),
          leave: () => setActiveColumn(null),
        };
        return member.window ? (
          <div
            key={member.account.key}
            role="cell"
            data-active={active}
            className={cn(CELL, "basis-full", ACTIVE)}
          >
            <PoolSegment
              account={member.account}
              window={member.window}
              reset={restores.get(member.account.key)}
              refillPercent={member.refillPercent}
              color={normalizeProviderAccentColor(member.account.accentColor) ?? undefined}
              now={now}
              focus={focus}
            />
          </div>
        ) : pool.kind === "monthly" && member.account.limits.zeroSpendCap ? (
          <div
            key={member.account.key}
            role="cell"
            data-active={active}
            className={cn(CELL, "basis-full", ACTIVE)}
          >
            <span className="flex h-9 min-w-0 items-center gap-2 rounded-sm border border-dashed border-border px-2 font-chrome text-xs whitespace-nowrap text-muted-foreground @3xl/limits:justify-center">
              <AccountName
                account={member.account}
                className="me-auto min-w-0 truncate font-sans text-sm font-medium text-foreground @3xl/limits:hidden"
              />
              <LockIcon className="size-3.5" aria-hidden />
              {gt`$0 cap`}
            </span>
          </div>
        ) : (
          <div
            key={member.account.key}
            role="cell"
            data-active={active}
            className={cn("hidden @3xl/limits:block", ACTIVE)}
          />
        );
      })}
      <div
        role="cell"
        className="flex basis-full items-center justify-end gap-3 py-2 font-chrome text-xs text-muted-foreground tabular-nums @3xl/limits:flex-col @3xl/limits:items-end @3xl/limits:justify-center @3xl/limits:gap-1 @3xl/limits:px-3.5"
      >
        {nextRefill && refillIn ? (
          <>
            <span aria-hidden className="me-auto @3xl/limits:hidden">
              <T>Pool refill</T>
            </span>
            <span aria-hidden className="text-sm font-semibold text-foreground">
              +{nextRefill.restoresPercent}%
            </span>
            <span aria-hidden className="inline-flex items-center gap-1.5 whitespace-nowrap">
              <RotateCwIcon className="size-3.5" />
              {refillIn}
            </span>
            <span className="sr-only">
              <T context="usage limit refill">
                Next pool refill: +<Var>{nextRefill.restoresPercent}</Var>% in <Var>{refillIn}</Var>
              </T>
            </span>
          </>
        ) : null}
      </div>
    </div>
  );
}

function PoolCreditsRow({
  accounts,
  now,
  activeColumn,
}: {
  readonly accounts: LimitPool["accounts"];
  readonly now: number;
  readonly activeColumn: number | null;
}) {
  const gt = useGT();
  const labels = new Set(
    accounts.flatMap(({ limits }) => limits.credits?.map((credit) => credit.label) ?? []),
  );
  if (labels.size === 0) return null;
  const sharedLabel = labels.size === 1 ? labels.values().next().value : undefined;
  return (
    <div
      role="row"
      className="flex flex-col border-b border-border @3xl/limits:col-span-full @3xl/limits:grid @3xl/limits:grid-cols-subgrid"
    >
      <div
        role="rowheader"
        className="flex items-center bg-card px-2 py-1.5 text-base font-semibold text-foreground @3xl/limits:bg-transparent @3xl/limits:px-3.5 @3xl/limits:text-sm"
      >
        {sharedLabel ?? gt`Provider credits`}
      </div>
      <div role="cell" className="hidden @3xl/limits:block" />
      {accounts.map((account, position) => {
        const credits = account.limits.credits;
        return (
          <div
            key={account.key}
            role="cell"
            data-active={activeColumn === position ? "" : undefined}
            className={cn(
              "min-w-0 px-2 py-3 wrap-anywhere @3xl/limits:px-3",
              ACTIVE,
              !credits?.length && "hidden @3xl/limits:block",
            )}
          >
            {credits?.length ? (
              <>
                <AccountName
                  account={account}
                  className="mb-1.5 block text-sm font-medium @3xl/limits:hidden"
                />
                <CreditBalances credits={credits} now={now} inTable sharedLabel={sharedLabel} />
              </>
            ) : null}
          </div>
        );
      })}
      <div role="cell" className="hidden @3xl/limits:block" />
    </div>
  );
}

function PoolGrid({
  pool,
  windows,
  now,
}: {
  readonly pool: LimitPool;
  readonly windows: readonly LimitPoolWindow[];
  readonly now: number;
}) {
  const showUsed = useClientSettings((settings) => settings.usageLimitsShowUsed);
  const m = useMessages();
  const [activeColumn, setActiveColumn] = useState<number | null>(null);
  return (
    <div
      role="table"
      className="flex flex-col @3xl/limits:grid"
      style={{
        gridTemplateColumns: `minmax(7.5rem, 11rem) minmax(5rem, 6.5rem) repeat(${pool.accounts.length}, minmax(8.5rem, 1fr)) minmax(8.5rem, 10rem)`,
      }}
    >
      <div
        role="row"
        className="hidden min-h-9 border-y border-border bg-card font-chrome text-xs text-muted-foreground @3xl/limits:col-span-full @3xl/limits:grid @3xl/limits:grid-cols-subgrid"
      >
        <span role="columnheader" className="flex items-center px-3.5">
          <T context="usage limit window column">Window</T>
        </span>
        <span role="columnheader" className="flex items-center px-3">
          {showUsed ? <T>Pool used</T> : <T>Pool left</T>}
        </span>
        {pool.accounts.map((account, position) => (
          <span
            key={account.key}
            role="columnheader"
            data-active={activeColumn === position ? "" : undefined}
            className="flex min-w-0 items-center gap-2.5 px-3 font-sans text-sm font-medium text-foreground underline-offset-4 data-active:text-(--instrument-lit-ink) data-active:underline"
          >
            <AccountName account={account} className="min-w-0 truncate" />
            <CreditCount count={account.limits.resetCredits?.availableCount ?? 0} />
          </span>
        ))}
        <span role="columnheader" className="flex items-center justify-end px-3.5 py-1 text-end">
          <T>Next pool refill</T>
        </span>
      </div>
      {windows.map((window) => {
        const details =
          pool.driver === "cursor" ? cursorUsageWindowDetails(window.id, pool, m) : undefined;
        return (
          <PoolWindowRow
            key={`${window.kind}:${window.id}`}
            pool={window}
            now={now}
            label={details?.label}
            description={details?.description}
            activeColumn={activeColumn}
            setActiveColumn={setActiveColumn}
          />
        );
      })}
      <PoolCreditsRow accounts={pool.accounts} now={now} activeColumn={activeColumn} />
    </div>
  );
}

type ExternalUsageLink = ReturnType<typeof collectExternalUsageLinks>[number];

function ExternalUsageMessage({ link }: { readonly link: ExternalUsageLink }) {
  return link.url === CHATGPT_USAGE_URL ? (
    <T>
      Noli cannot show limits for ChatGPT connections. View your usage in ChatGPT, or use a Codex
      CLI subscription login to see limits here.
    </T>
  ) : (
    (link.message ?? null)
  );
}

function ManageUsageButton({ link }: { readonly link: ExternalUsageLink }) {
  const gt = useGT();
  return (
    <Button
      variant="ghost-muted"
      size="xs"
      onClick={() => void ensureLocalApi().shell.openExternal(link.url)}
    >
      {gt`Manage usage`}
      <ExternalLinkIcon className="size-3.5" aria-hidden="true" />
    </Button>
  );
}

/** A provider that already has limit bars keeps its external usage note behind an info button. */
function ExternalUsageInfo({ link }: { readonly link: ExternalUsageLink }) {
  return (
    <Popover>
      <PopoverTrigger
        openOnHover
        render={<Button size="icon-micro" variant="ghost-muted" aria-label={link.label} />}
      >
        <InfoIcon className="size-3.5" />
      </PopoverTrigger>
      <PopoverPopup
        side="bottom"
        align="start"
        width="md"
        padding="compact"
        aria-label={link.label}
      >
        <div className="flex flex-col items-start gap-1.5 text-xs">
          <p className="text-foreground">
            <ExternalUsageMessage link={link} />
          </p>
          <p className="break-words text-muted-foreground">{link.accounts.join(", ")}</p>
          <span className="-ms-2">
            <ManageUsageButton link={link} />
          </span>
        </div>
      </PopoverPopup>
    </Popover>
  );
}

function PoolSection({
  pool,
  now,
  links,
}: {
  readonly pool: LimitPool;
  readonly now: number;
  readonly links: readonly ExternalUsageLink[];
}) {
  const label = providerClients.get(pool.driver)?.label ?? String(pool.driver);
  const count = pool.accounts.length;
  const gt = useGT();
  return (
    <section className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1">
        <h2 className="flex items-center gap-2.5 text-lg font-medium text-foreground">
          <ProviderInstanceIcon
            standsFor="account"
            driverKind={pool.driver}
            displayName={label}
            indicatorBackground="var(--background)"
            className="size-5"
            iconClassName="size-5 text-foreground/80"
          />
          {label}
        </h2>
        <span className="font-chrome text-chrome text-muted-foreground tabular-nums">
          {gt`${plural(
            { count },
            {
              one: part`${{ count }} account`,
              other: part`${{ count }} accounts`,
            },
          )}`}
        </span>
        {links.map((link) => (
          <ExternalUsageInfo key={`${link.driver}:${link.url}`} link={link} />
        ))}
        <span className="ms-auto flex items-center gap-1">
          {links.map((link) => (
            <ManageUsageButton key={`${link.driver}:${link.url}`} link={link} />
          ))}
        </span>
      </div>
      {/* Accounts keep a readable width, so a crowded pool scrolls sideways instead of clipping. */}
      <div
        data-limits-scroll=""
        role="region"
        tabIndex={0}
        aria-label={gt`${{ provider: label }} limits`}
        className="overflow-x-auto rounded-xs"
      >
        <PoolGrid pool={pool} windows={displayLimitWindows(pool)} now={now} />
      </div>
    </section>
  );
}

export function UsageLimitsPooled({
  presentations,
  now,
}: {
  readonly presentations: Parameters<typeof collectLimitAccounts>[0];
  readonly now: number;
}) {
  const showUsed = useClientSettings((settings) => settings.usageLimitsShowUsed);
  const gt = useGT();
  const m = useMessages();
  const [segmentPopover] = useState(() => PopoverCreateHandle<SegmentPayload>());
  const segmentPopoverActions = useRef<PopoverPrimitive.Root.Actions | null>(null);
  const pools = collectLimitPools(collectLimitAccounts(presentations), now);
  const quotaSources = collectHttpQuotaSources(presentations);
  const notices = collectLimitNotices(presentations, m);
  const externalLinks = collectExternalUsageLinks(presentations, m);
  const unplacedLinks = externalLinks.filter(
    (link) => !pools.some((pool) => pool.driver === link.driver),
  );
  return (
    <div className="@container/limits flex flex-col gap-6">
      {pools.length > 0 ? <UsageLimitsLegend /> : null}
      {pools.length === 0 &&
      notices.length === 0 &&
      externalLinks.length === 0 &&
      quotaSources.length === 0 ? (
        <p className="text-sm text-muted-foreground">
          <T>No provider on the selected environments reports subscription limits.</T>
        </p>
      ) : null}
      <SegmentPopoverContext value={segmentPopover}>
        {pools.map((pool) => (
          <Fragment key={pool.driver}>
            <PoolSection
              pool={pool}
              now={now}
              links={externalLinks.filter((link) => link.driver === pool.driver)}
            />
          </Fragment>
        ))}
      </SegmentPopoverContext>
      <Popover handle={segmentPopover} actionsRef={segmentPopoverActions}>
        {({ payload }) =>
          payload ? (
            <ActiveSegmentPopover
              handle={segmentPopover}
              actions={segmentPopoverActions}
              payload={payload}
              pools={pools}
              now={now}
            />
          ) : null
        }
      </Popover>
      {quotaSources.map((source) => (
        <section key={source.key} className="space-y-3 rounded-xl border p-4">
          <h2 className="text-sm font-medium">{source.label}</h2>
          {source.quotaAccounts?.map((account) => (
            <div key={account.id} className="space-y-1">
              <h3 className="text-sm font-medium">{account.label}</h3>
              {account.windows.map((window) => {
                const remaining = remainingPercent(window);
                const reset = formatResetsIn(window, now, m);
                return (
                  <div
                    key={window.id}
                    className="flex justify-between gap-3 text-sm text-muted-foreground"
                  >
                    <span>{window.label}</span>
                    <span>
                      {showUsed
                        ? gt`${{ used: usageLimitDisplayPercent(remaining, true) }}% used`
                        : gt`${{ remaining }}% left`}
                      {reset ? ` · ${reset}` : ""}
                    </span>
                  </div>
                );
              })}
            </div>
          ))}
        </section>
      ))}
      {unplacedLinks.map((link) => (
        <section
          key={`${link.driver}:${link.url}`}
          className="flex flex-wrap items-center justify-between gap-3 rounded-xl border p-4"
        >
          <div className="flex min-w-0 flex-1 items-center gap-3">
            {link.url === CHATGPT_USAGE_URL ? (
              <OpenAI className="size-5 shrink-0" aria-hidden="true" />
            ) : null}
            <div className="min-w-0 space-y-1">
              <h2 className="text-sm font-medium">{link.label}</h2>
              <p className="text-xs break-words text-muted-foreground">
                {link.accounts.join(", ")}
              </p>
              <p className="max-w-xl text-xs text-muted-foreground empty:hidden">
                <ExternalUsageMessage link={link} />
              </p>
            </div>
          </div>
          <ManageUsageButton link={link} />
        </section>
      ))}
      <LimitNotices notices={notices} />
    </div>
  );
}

function LimitNotices({ notices }: { readonly notices: readonly string[] }) {
  if (notices.length === 0) return null;
  return (
    <Alert variant="warning" controlAlignment="first-line">
      <AlertTriangleIcon />
      {notices.map((notice) => (
        <AlertTitle key={notice} className="break-words">
          {notice}
        </AlertTitle>
      ))}
    </Alert>
  );
}
