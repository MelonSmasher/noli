import type { EnvironmentId } from "@noli/contracts";
import { useGT } from "gt-react";
import { use } from "react";
import { ChevronUpIcon, ClockIcon, FootprintsIcon } from "lucide-react";

import { brailleDots, BRAILLE_CELL } from "~/brand/braille";
import { effortRankForLevels } from "~/brand/effort";
import { useFormattingLocale } from "~/i18n/I18nProvider";
import { formatContextWindowTokens } from "~/lib/contextWindow";
import { tickTextContent } from "~/lib/tickTextContent";
import { cn } from "~/lib/utils";
import { BrailleSpinner } from "../motion/BrailleSpinner";
import { HiddenThreadContext } from "./backgroundThread";
import { EffortBrain } from "../motion/EffortBrain";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { SharedTooltipTrigger } from "../ui/shared-tooltip";
import { resolveEffortGlyph } from "./EffortGlyph";
import { ProviderInstanceIcon } from "./ProviderInstanceIcon";
import { formatStatusBarClock, type StatusBarModel } from "./StatusBar.logic";

const IDLE_DOTS = brailleDots("⠿");

function Separator() {
  return (
    <span aria-hidden className="shrink-0 text-muted-foreground/40 select-none">
      ›
    </span>
  );
}

function IdleGlyph() {
  return (
    <svg
      aria-hidden
      viewBox={BRAILLE_CELL.viewBox}
      className="h-3.5 w-2 shrink-0 fill-current text-muted-foreground/60"
    >
      {IDLE_DOTS.map(({ dot, cx, cy, r }) => (
        <circle key={dot} cx={cx} cy={cy} r={r} />
      ))}
    </svg>
  );
}

function ActivitySegment(props: {
  readonly activity: StatusBarModel["activity"];
  readonly workStartedAt: string | null;
  readonly environmentId: EnvironmentId;
  readonly offscreen: boolean;
}) {
  const gt = useGT();
  const label =
    props.activity === "working"
      ? gt({ context: "thread status" })`Working`
      : props.activity === "waiting"
        ? gt({ context: "thread status" })`Waiting`
        : gt({ context: "thread status" })`Idle`;
  const startedAt = props.workStartedAt;
  // A thread kept mounted behind another view, or squeezed out by a maximized panel, holds its
  // clock still; showing it again rewrites the time from the turn's start.
  const hidden = use(HiddenThreadContext);
  return (
    <SharedTooltipTrigger
      label={label}
      render={
        <span
          role="group"
          tabIndex={0}
          aria-label={label}
          data-status-bar-activity={props.activity}
          className="relative flex h-full shrink-0 items-center gap-1.5 px-2.5 whitespace-nowrap text-primary outline-none focus-visible:bg-accent forced-colors:focus-visible:outline @max-[40rem]:px-1.5"
        />
      }
    >
      {props.activity === "working" ? (
        <BrailleSpinner running aria-hidden className="size-4" />
      ) : props.activity === "waiting" ? (
        <ClockIcon
          aria-hidden
          className="size-3.5 text-muted-foreground [&_circle]:[stroke-dasharray:2_2]"
        />
      ) : (
        <IdleGlyph />
      )}
      {startedAt !== null ? (
        <span
          role="timer"
          data-status-bar-clock
          className="text-foreground/80"
          ref={tickTextContent(
            (nowMs) => formatStatusBarClock(startedAt, props.environmentId, nowMs),
            !hidden && !props.offscreen,
          )}
        />
      ) : null}
    </SharedTooltipTrigger>
  );
}

function EffortSegment({ effort }: { readonly effort: NonNullable<StatusBarModel["effort"]> }) {
  const gt = useGT();
  const glyph = resolveEffortGlyph(effort.descriptor, effort.current);
  const tooltip = effort.auto
    ? gt`Effort: ${{ level: effort.label }}, chosen by Auto`
    : gt`Effort: ${{ level: effort.label }}`;
  return (
    <SharedTooltipTrigger
      label={tooltip}
      render={
        <span
          role="group"
          tabIndex={0}
          aria-label={tooltip}
          className="relative flex h-full shrink-0 items-center gap-1.5 px-2.5 whitespace-nowrap outline-none focus-visible:bg-accent forced-colors:focus-visible:outline @max-[40rem]:px-1.5"
        />
      }
    >
      {glyph && glyph.special === null ? (
        <EffortBrain rank={effortRankForLevels(glyph.count, glyph.filled)} height={14} />
      ) : (
        <span>{effort.label}</span>
      )}
    </SharedTooltipTrigger>
  );
}

function ModelSegment({ model }: { readonly model: NonNullable<StatusBarModel["model"]> }) {
  const gt = useGT();
  const tooltip =
    model.prewalk === "plan"
      ? gt`Planning on ${{ model: model.label }}`
      : model.fallback
        ? gt`Model: ${{ model: model.label }}, moved here by fallback`
        : gt`Model: ${{ model: model.label }}`;
  const account = model.showAccount ? (model.entry?.displayName ?? null) : null;
  return (
    <SharedTooltipTrigger
      label={
        account === null ? (
          tooltip
        ) : (
          <span className="flex flex-col">
            <span>{tooltip}</span>
            <span className="text-muted-foreground">{account}</span>
          </span>
        )
      }
      render={
        <span
          role="group"
          tabIndex={0}
          aria-label={account === null ? tooltip : gt`${{ label: tooltip }} (${{ account }})`}
          data-status-bar-model
          className={cn(
            "relative flex h-full min-w-0 shrink items-center gap-1.5 px-2.5 whitespace-nowrap outline-none focus-visible:bg-accent forced-colors:focus-visible:outline @max-[40rem]:px-1.5",
            model.prewalk === "plan" && "text-primary",
          )}
        />
      }
    >
      {model.prewalk === "plan" ? <FootprintsIcon aria-hidden className="size-3.5" /> : null}
      {model.entry ? (
        <ProviderInstanceIcon
          driverKind={model.entry.driverKind}
          displayName={model.entry.displayName}
          accentColor={model.entry.accentColor}
          acpRegistryAgentId={model.entry.acpRegistryAgentId}
          acpRegistryIconUrl={model.entry.acpRegistryIconUrl}
          showBadge={model.showAccount}
          className="size-3.5"
          iconClassName="size-3.5"
          indicatorBackground="var(--background)"
          badgeClassName="right-[-0.25rem] bottom-[-0.25rem] h-2.5 min-w-2.5 px-0.5 text-5xs"
        />
      ) : null}
      <span className="min-w-0 truncate">{model.label}</span>
    </SharedTooltipTrigger>
  );
}

function ContextMeter({ context }: { readonly context: NonNullable<StatusBarModel["context"]> }) {
  const locale = useFormattingLocale();
  return (
    <>
      {context.percent !== null ? (
        <span>{(context.percent / 100).toLocaleString(locale, { style: "percent" })}</span>
      ) : null}
      {context.percent !== null ? (
        <span
          aria-hidden
          className="relative h-[3px] max-w-48 min-w-12 flex-1 rounded-full @max-[30rem]:hidden bg-muted-foreground/30 dark:bg-muted-foreground/20 forced-colors:outline"
        >
          {context.percent > 0 ? (
            <span
              className={cn(
                "absolute inset-y-0 left-0 rounded-full forced-colors:bg-[Highlight]",
                context.tone === "error"
                  ? "bg-error"
                  : context.tone === "warning"
                    ? "bg-warning"
                    : "bg-muted-foreground",
              )}
              style={{ width: `max(${context.percent}%, 3px)` }}
            />
          ) : null}
          {context.thresholdPercent !== null ? (
            <span
              className="absolute -top-[3px] h-[9px] w-px -translate-x-1/2 bg-foreground/75"
              style={{ left: `clamp(0.5px, ${context.thresholdPercent}%, calc(100% - 0.5px))` }}
            />
          ) : null}
        </span>
      ) : null}
      <span className="min-w-0 truncate">
        {formatContextWindowTokens(context.usedTokens, locale)}
        {context.maxTokens !== null
          ? ` / ${formatContextWindowTokens(context.maxTokens, locale)}`
          : null}
      </span>
    </>
  );
}

function ContextSegment(props: {
  readonly context: NonNullable<StatusBarModel["context"]>;
  readonly onCompact: (() => void) | null;
  readonly compactDisabled: boolean;
}) {
  const gt = useGT();
  const locale = useFormattingLocale();
  const { context } = props;
  const used = context.usedTokens.toLocaleString(locale);
  const tooltip =
    context.maxTokens !== null && context.percent !== null
      ? gt`Context: ${{ percent: (context.percent / 100).toLocaleString(locale, { style: "percent" }) }} used, ${{ used }} of ${{ max: context.maxTokens.toLocaleString(locale) }} tokens`
      : gt`Context: ${{ used }} tokens used`;
  const className = cn(
    "relative flex h-full max-w-80 min-w-0 flex-auto items-center gap-2 px-2.5 whitespace-nowrap outline-none focus-visible:bg-accent forced-colors:focus-visible:outline @max-[40rem]:gap-1.5 @max-[40rem]:px-1.5",
    context.tone === "error"
      ? "text-error-foreground"
      : context.tone === "warning"
        ? "text-warning-foreground"
        : null,
  );
  if (props.onCompact === null) {
    return (
      <SharedTooltipTrigger
        label={tooltip}
        render={
          <span
            role="group"
            tabIndex={0}
            aria-label={tooltip}
            data-status-bar-context
            className={className}
          />
        }
      >
        <ContextMeter context={context} />
      </SharedTooltipTrigger>
    );
  }
  const onCompact = props.onCompact;
  return (
    <Menu>
      <SharedTooltipTrigger
        label={tooltip}
        render={
          <MenuTrigger
            render={
              <button
                type="button"
                aria-label={tooltip}
                data-status-bar-context
                className={cn(
                  className,
                  "cursor-pointer hover:bg-accent data-popup-open:bg-accent",
                )}
              />
            }
          />
        }
      >
        <ContextMeter context={context} />
        <ChevronUpIcon aria-hidden className="size-3 shrink-0 text-muted-foreground" />
      </SharedTooltipTrigger>
      <MenuPopup side="top" align="start" width="content">
        <MenuItem disabled={props.compactDisabled} onClick={onCompact}>
          <span className="flex flex-col">
            <span>{gt({ context: "context window action" })`Compact`}</span>
            <span className="text-xs text-muted-foreground">
              {gt`Summarize the conversation to free context`}
            </span>
          </span>
        </MenuItem>
      </MenuPopup>
    </Menu>
  );
}

/** The open thread's status along the bottom of the chat: activity, turn clock, effort, model and context. */
export function StatusBar(props: {
  readonly model: StatusBarModel;
  readonly environmentId: EnvironmentId;
  readonly onCompact: (() => void) | null;
  readonly compactDisabled: boolean;
  /** The chat column is collapsed behind a maximized right panel. */
  readonly offscreen: boolean;
}) {
  const gt = useGT();
  const { model } = props;
  return (
    <footer
      aria-label={gt`Thread status bar`}
      data-status-bar
      className="@container box-content flex h-7 shrink-0 items-center pr-safe pb-safe pl-safe overflow-hidden border-t border-border/60 bg-background font-mono text-xs font-medium text-muted-foreground tabular-nums"
    >
      <ActivitySegment
        activity={model.activity}
        workStartedAt={model.workStartedAt}
        environmentId={props.environmentId}
        offscreen={props.offscreen}
      />
      {model.effort ? (
        <>
          <Separator />
          <EffortSegment effort={model.effort} />
        </>
      ) : null}
      {model.model ? (
        <>
          <Separator />
          <ModelSegment model={model.model} />
        </>
      ) : null}
      {model.context ? (
        <>
          <Separator />
          <ContextSegment
            context={model.context}
            onCompact={props.onCompact}
            compactDisabled={props.compactDisabled}
          />
        </>
      ) : null}
    </footer>
  );
}
