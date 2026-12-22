import { useAtomValue } from "@effect/atom-react";
import {
  handoffRequestDisplay,
  type HandoffRequestItem,
  handoffRequestTarget,
} from "@noli/client-runtime/handoff-request";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@noli/client-runtime/state/runtime";
import {
  type EnvironmentId,
  type OrchestrationV2ProjectedTurnItem,
  type ProjectId,
} from "@noli/contracts";
import { T, msg, useGT, useMessages } from "gt-react";
import { CheckIcon, LockIcon, MinusIcon, MonitorUpIcon } from "lucide-react";
import { useRef, useState } from "react";

import { useEnvironmentQuery } from "~/state/query";
import { canMoveThreadsAtom, threadHandoffEnvironment } from "~/state/threadHandoff";
import { useAtomCommand } from "~/state/use-atom-command";
import { Button } from "../ui/button";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { useHandoffProject } from "./useHandoffProject";
import { WorkLogRow } from "./WorkLog";

const TITLE = msg("Move this thread");

/** An agent's ask to move its thread: the user picks the machine and moves it, or declines. */
export function HandoffRequestCard(props: {
  readonly environmentId: EnvironmentId;
  readonly item: HandoffRequestItem;
  readonly visibility: OrchestrationV2ProjectedTurnItem["visibility"];
}) {
  const m = useMessages();
  const display = handoffRequestDisplay(props.item, props.visibility, m);
  if (display.kind === "pending") {
    return <PendingHandoffRequest environmentId={props.environmentId} item={props.item} />;
  }
  const Icon =
    display.kind === "pending-elsewhere" ? LockIcon : display.accepted ? CheckIcon : MinusIcon;
  return (
    <WorkLogRow
      data-v2-item-type={props.item.type}
      icon={<Icon className="size-3.5 text-icon-muted" aria-hidden />}
      label={
        <>
          {m(TITLE)} · {display.label}
        </>
      }
    />
  );
}

function PendingHandoffRequest(props: {
  readonly environmentId: EnvironmentId;
  readonly item: HandoffRequestItem;
}) {
  const gt = useGT();
  const m = useMessages();
  const { item } = props;
  const canMove = useAtomValue(canMoveThreadsAtom(props.environmentId));
  const targets = useEnvironmentQuery(
    threadHandoffEnvironment.options({
      environmentId: props.environmentId,
      input: { threadId: item.threadId },
    }),
  );
  const start = useAtomCommand(threadHandoffEnvironment.start, { reportFailure: false });
  const cancel = useAtomCommand(threadHandoffEnvironment.cancel, { reportFailure: false });
  const [picked, setPicked] = useState<EnvironmentId | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Two clicks can land before a render.
  const inFlight = useRef(false);
  const options = targets.data?.options ?? [];
  const target = handoffRequestTarget(options, picked ?? item.environmentId);
  const suggestedProject =
    target?.environmentId === item.environmentId ? item.projectId : undefined;
  const needsProject = suggestedProject === undefined && target?.projectSelectionRequired === true;
  const project = useHandoffProject(
    { environmentId: props.environmentId, threadId: item.threadId },
    target?.environmentId,
    needsProject,
    submitting || !canMove,
    target?.projectChoices,
  );

  const answer = async (send: () => ReturnType<typeof start> | ReturnType<typeof cancel>) => {
    if (inFlight.current) return;
    inFlight.current = true;
    setSubmitting(true);
    setError(null);
    const result = await send().finally(() => {
      inFlight.current = false;
      setSubmitting(false);
    });
    if (result._tag !== "Failure" || isAtomCommandInterrupted(result)) return;
    const failure = squashAtomCommandFailure(result);
    setError(failure instanceof Error ? failure.message : gt`The thread could not be moved.`);
  };
  const disabled = submitting || !canMove;

  const move = (environmentId: EnvironmentId, projectId?: ProjectId) =>
    start({
      environmentId: props.environmentId,
      input: {
        threadId: item.threadId,
        environmentId,
        turnItemId: item.id,
        ...(projectId === undefined ? {} : { projectId }),
      },
    });

  const moveToTarget = (projectId?: ProjectId) => {
    if (target !== undefined) void answer(() => move(target.environmentId, projectId));
  };

  return (
    <section
      data-v2-item-type={item.type}
      aria-label={m(TITLE)}
      className="flex min-w-0 flex-col rounded-xl border border-border/60 bg-card p-1"
    >
      <div className="flex min-h-9 min-w-0 items-center gap-2 px-2.5 pb-1">
        <MonitorUpIcon aria-hidden className="size-4 shrink-0 text-icon-muted" />
        <h3 className="min-w-0 flex-1 text-sm font-medium text-foreground">
          <T>Move this thread to another machine?</T>
        </h3>
      </div>
      <div className="flex min-w-0 flex-col gap-2.5 rounded-lg border border-border bg-background px-2.5 pt-2 pb-2.5">
        <p className="min-w-0 px-1 text-xs text-muted-foreground">
          <T>
            It moves with its conversation and its code, uncommitted changes included. This copy
            becomes read-only.
          </T>
        </p>
        <Select
          value={target?.environmentId ?? null}
          disabled={disabled || options.length === 0}
          onValueChange={(value) => {
            if (value) setPicked(value);
          }}
        >
          <SelectTrigger size="sm" aria-label={gt`Machine to continue on`}>
            <SelectValue>
              {target?.label ??
                (targets.data === null && targets.error === null
                  ? gt`Asking linked machines…`
                  : gt`Choose a machine`)}
            </SelectValue>
          </SelectTrigger>
          <SelectPopup alignItemWithTrigger={false}>
            {options.map((option) => (
              <SelectItem
                key={option.environmentId}
                value={option.environmentId}
                disabled={option.reason !== null && !option.projectSelectionRequired}
              >
                {option.reason === null || option.projectSelectionRequired
                  ? option.label
                  : `${option.label}: ${option.reason}`}
              </SelectItem>
            ))}
          </SelectPopup>
        </Select>
        {project.picker}
        {needsProject && project.picker === null && project.clone === undefined ? (
          <p className="px-1 text-xs text-muted-foreground">
            {target?.reason ?? gt`No project is available on this machine.`}
          </p>
        ) : null}
        {(error ?? targets.error) !== null ? (
          <p role="alert" className="px-1 text-xs text-destructive">
            {error ?? targets.error}
          </p>
        ) : !canMove ? (
          <p className="px-1 text-xs text-muted-foreground">
            <T>Only someone who can run agents on this machine can move it or decline.</T>
          </p>
        ) : null}
        <div className="flex flex-wrap items-center justify-end gap-1">
          <Button
            type="button"
            disabled={
              disabled ||
              target === undefined ||
              (needsProject && !project.projectId && !project.clone)
            }
            onClick={() => {
              if (project.clone) project.clone(moveToTarget);
              else moveToTarget(project.projectId ?? suggestedProject);
            }}
          >
            {project.clone ? gt`Add project and move` : gt`Move`}
          </Button>
          <Button
            type="button"
            variant="ghost-muted"
            disabled={disabled}
            onClick={() =>
              void answer(() =>
                cancel({
                  environmentId: props.environmentId,
                  input: { threadId: item.threadId, turnItemId: item.id },
                }),
              )
            }
          >
            <T>Not now</T>
          </Button>
        </div>
      </div>
    </section>
  );
}
