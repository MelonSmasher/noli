import { mSource, useMessages, msg, useGT } from "gt-react";
import { thrownErrorMessage } from "@noli/client-runtime/errors";
import type { MessageResolver } from "~/i18n/messages";
import {
  type OrchestrationV2LimitRecovery,
  type OrchestrationV2LimitRecoveryUpdate,
  type OrchestrationV2Rollover,
  type RunId,
} from "@noli/contracts";
import { type TimestampFormat } from "@noli/contracts/settings";
import { deadlineStore } from "@noli/client-runtime/clock";
import { limitRecoveryOwnsSnooze } from "@noli/client-runtime/state/thread-execution";
import { GaugeIcon } from "lucide-react";
import { useState } from "react";
import { useDeadlinePassed } from "../../hooks/useDeadline";
import { InlineButton } from "../ui/button";
import { formatUpcomingTimestamp } from "../../timestampFormat";
import { toastManager } from "../ui/toast";
import type { ComposerBannerStackItem } from "./ComposerBannerStack";

/** Noli's decision for this run: an offer to continue elsewhere, or another account freeing up. */
type RolloverProps = {
  status: OrchestrationV2Rollover["status"];
  /** The account, model or both the turn would continue on. */
  target: string;
  availableAt: string | null;
};

type RecoveryProps = {
  runId: RunId;
  resetAt: string | null;
  stoppedAt: string;
  settled: boolean;
  requestPending: boolean;
  snoozedUntil: string | null;
  recovery: OrchestrationV2LimitRecovery | null;
  timestampFormat: TimestampFormat;
  resetPassed?: boolean;
  displayPassed?: boolean;
  onChange: (recovery: OrchestrationV2LimitRecoveryUpdate) => Promise<void>;
  rollover?: RolloverProps | null;
  onAcceptRollover?: () => Promise<void>;
};

function parseEpochMs(isoDate: string | null): number | null {
  if (isoDate === null) return null;
  const parsed = Date.parse(isoDate);
  return Number.isFinite(parsed) ? parsed : null;
}

function limitRecoveryScheduleState(
  props: Pick<
    RecoveryProps,
    "runId" | "resetAt" | "stoppedAt" | "settled" | "requestPending" | "recovery" | "snoozedUntil"
  >,
) {
  // The server refuses recovery changes while a request is pending.
  const canSchedule =
    !props.settled &&
    !props.requestPending &&
    props.resetAt !== null &&
    Date.parse(props.resetAt) > Date.parse(props.stoppedAt);
  const resumes =
    canSchedule &&
    props.recovery?.runId === props.runId &&
    props.recovery.resetAt === props.resetAt &&
    props.recovery.autoResume;
  const displayAt =
    resumes &&
    props.resetAt &&
    props.snoozedUntil &&
    Date.parse(props.snoozedUntil) > Date.parse(props.resetAt)
      ? props.snoozedUntil
      : props.resetAt;
  return { canSchedule, resumes, displayAt };
}

export function useUsageLimitRecoveryBannerItem(
  props: RecoveryProps | null,
  providedResolve?: MessageResolver,
): ComposerBannerStackItem | null {
  const currentMessages = useMessages();
  const resolve = providedResolve ?? currentMessages;
  const displayAt = props === null ? null : limitRecoveryScheduleState(props).displayAt;
  const resetPassed = useDeadlinePassed(props === null ? null : parseEpochMs(props.resetAt));
  const displayPassed = useDeadlinePassed(parseEpochMs(displayAt));
  if (props === null) return null;
  return usageLimitRecoveryBannerItem({ ...props, resetPassed, displayPassed }, resolve);
}

function usageLimitRecoveryBannerItem(
  props: RecoveryProps,
  resolve: MessageResolver = mSource,
): ComposerBannerStackItem {
  const { runId, resetAt, timestampFormat } = props;
  const { canSchedule, resumes, displayAt } = limitRecoveryScheduleState(props);
  const resetAtMs = parseEpochMs(resetAt);
  const displayAtMs = parseEpochMs(displayAt);
  const resetPassed = props.resetPassed ?? (resetAtMs !== null && resetAtMs <= Date.now());
  const displayPassed = props.displayPassed ?? (displayAtMs !== null && displayAtMs <= Date.now());
  const rollover = props.rollover ?? null;
  const offered = rollover?.status === "offered" && !props.settled && !props.requestPending;
  const recoveryActions =
    canSchedule || offered ? (
      <span className="flex flex-wrap items-center gap-x-3 gap-y-1">
        {offered && rollover !== null && props.onAcceptRollover ? (
          <RolloverAction
            key={`${runId}:rollover`}
            target={rollover.target}
            onAccept={props.onAcceptRollover}
          />
        ) : null}
        {canSchedule ? <RecoveryActions key={`${runId}:${resetAt}`} {...props} /> : null}
      </span>
    ) : null;
  const resumesUpcoming = resumes && !displayPassed;
  const shownAt = resumesUpcoming ? displayAt : resetAt;
  const formattedTime = shownAt
    ? formatUpcomingTimestamp(shownAt, timestampFormat, undefined, undefined, resolve)
    : null;
  const resetDescription =
    formattedTime !== null
      ? resumesUpcoming
        ? resolve(msg`Resumes ${{ time: formattedTime }}`)
        : resetPassed
          ? resolve(msg`Reset ${{ time: formattedTime }}`)
          : resolve(msg`Resets ${{ time: formattedTime }}`)
      : resolve(msg("Reset time unavailable; retry manually"));
  const availableAt =
    rollover?.status === "waiting" && rollover.availableAt !== null
      ? formatUpcomingTimestamp(
          rollover.availableAt,
          timestampFormat,
          undefined,
          undefined,
          resolve,
        )
      : null;
  const target = rollover?.target ?? "";
  const description =
    rollover?.status === "offered"
      ? resolve(msg`${{ reset: resetDescription }} · ${{ target }} has usage left`)
      : rollover?.status === "accepted"
        ? resolve(msg`Continuing on ${{ target }}…`)
        : availableAt !== null
          ? resolve(
              msg`${{ reset: resetDescription }} · ${{ target }} has usage again ${{ time: availableAt }}`,
            )
          : resetDescription;
  return {
    id: `usage-limit-recovery:${runId}`,
    variant: "warning",
    group: "environment",
    icon: <GaugeIcon />,
    title: resolve(msg("Usage limit reached")),
    description,
    actions: recoveryActions,
  };
}

/** Takes Noli's offer; the label changes at once and a failure says so and restores it. */
function RolloverAction({ target, onAccept }: { target: string; onAccept: () => Promise<void> }) {
  const gt = useGT();
  const m = useMessages();
  const [pending, setPending] = useState(false);
  async function accept() {
    setPending(true);
    try {
      await onAccept();
    } catch (cause) {
      toastManager.add({
        type: "error",
        title: m(msg("Could not continue on another account")),
        description: thrownErrorMessage(cause, m) ?? m(msg("An error occurred.")),
      });
    }
    // Once recorded, the banner follows the thread; an offer that returns is clickable again.
    setPending(false);
  }
  return (
    <InlineButton touchTarget="padded" disabled={pending} onClick={() => void accept()}>
      {pending ? gt`Continuing…` : gt`Continue on ${{ target }}`}
    </InlineButton>
  );
}

function RecoveryActions({ runId, resetAt, recovery, snoozedUntil, onChange }: RecoveryProps) {
  const m = useMessages();
  const gt = useGT();
  const [pendingAction, setPendingAction] = useState<"resume" | "snooze" | null>(null);
  const pending = pendingAction !== null;

  const scheduled =
    recovery?.runId === runId && recovery.resetAt === resetAt && recovery.autoResume;
  // The server leaves snoozedUntil in place after the timer wakes the thread,
  // so a snooze whose reset has passed is no longer active.
  const resetPassed = useDeadlinePassed(resetAt === null ? null : Date.parse(resetAt));
  const snoozed =
    limitRecoveryOwnsSnooze({ runId, resetAt, recovery, snoozedUntil }) && !resetPassed;
  async function toggle(action: "resume" | "snooze") {
    if (resetAt === null) return;
    if (action === "snooze" && !snoozed && Date.parse(resetAt) <= Date.now()) {
      toastManager.add({
        type: "error",
        title: m(msg("Could not snooze thread")),
        description: m(msg("The reset time has passed. Retry the thread manually.")),
      });
      // The deadline timer can lag after a throttled tab or sleep; disable now.
      deadlineStore(Date.parse(resetAt)).refresh();
      return;
    }
    setPendingAction(action);
    try {
      await onChange({
        runId,
        resetAt,
        ...(action === "resume" ? { autoResume: !scheduled } : { snooze: !snoozed }),
      });
    } catch (cause) {
      toastManager.add({
        type: "error",
        title:
          action === "resume"
            ? m(msg("Could not change auto-resume"))
            : m(msg("Could not snooze thread")),
        description: thrownErrorMessage(cause, m) ?? m(msg("An error occurred.")),
      });
    }
    setPendingAction(null);
  }
  // Inline errors would widen the actions column and crush the title.
  return (
    <span className="flex flex-wrap items-center gap-x-3 gap-y-1 px-1">
      <InlineButton touchTarget="padded" disabled={pending} onClick={() => void toggle("resume")}>
        {pendingAction === "resume"
          ? gt`Saving...`
          : scheduled
            ? gt`Cancel auto-resume`
            : resetPassed
              ? gt`Resume now`
              : gt`Resume at reset`}
      </InlineButton>
      <InlineButton
        touchTarget="padded"
        disabled={pending || (!snoozed && resetPassed)}
        onClick={() => void toggle("snooze")}
      >
        {pendingAction === "snooze"
          ? gt`Saving...`
          : snoozed
            ? gt`Wake now`
            : gt`Snooze until reset`}
      </InlineButton>
    </span>
  );
}
