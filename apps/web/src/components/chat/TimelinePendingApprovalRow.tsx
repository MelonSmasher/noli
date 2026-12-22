import {
  FULL_ACCESS_OVERRIDE_QUESTION,
  fullAccessOverrideExplanation,
  PUSH_HOOKS_APPROVAL_LABEL,
  PUSH_HOOKS_APPROVAL_QUESTION,
} from "@noli/client-runtime/state/thread-requests";
import { msg, T, useMessages, type Msg } from "gt-react";
import { STATUS_GLYPHS } from "@noli/shared/brand/glyphs";
import { BrailleGlyph } from "../motion/BrailleGlyph";
import { memo, use } from "react";
import { type PendingApproval } from "../../session-logic";
import { InlineButton } from "../ui/button";
import { Popover, PopoverPopup, PopoverTrigger } from "../ui/popover";
import { ApprovalText } from "./ApprovalText";
import { ComposerPendingApprovalActions } from "./ComposerPendingApprovalActions";
import { DockerApprovalActions, DockerApprovalQuestion } from "./DockerApproval";
import { PushHooksApprovalDetails } from "./PushHooksApprovalDetails";
import { TimelineRowCtx } from "./timelineRowContext";

const APPROVAL_PRESENTATION = {
  command: {
    label: msg("Command approval"),
    detailLabel: msg({ context: "noun, shell command awaiting approval" })`Command`,
  },
  "file-change": { label: msg("File change approval"), detailLabel: msg("File change") },
  "file-read": { label: msg("File read approval"), detailLabel: msg("File to read") },
  permission: { label: msg("App permission approval"), detailLabel: msg("Permission request") },
  "mcp-elicitation": { label: msg("App access approval"), detailLabel: msg("App access request") },
  docker: { label: msg("Docker approval"), detailLabel: msg("Docker request") },
} satisfies Record<PendingApproval["requestKind"], { label: string; detailLabel: string | Msg }>;

/** A pending approval as one card: what is asked, the request itself, then the answers. */
export const TimelinePendingApprovalRow = memo(function TimelinePendingApprovalRow({
  approval,
}: {
  approval: PendingApproval;
}) {
  const {
    respondingRequestIds,
    canOperateThread,
    onRespondToApproval,
    threadRef,
    activeThreadEnvironmentId,
  } = use(TimelineRowCtx);
  const m = useMessages();
  const presentation = APPROVAL_PRESENTATION[approval.requestKind];
  // Noli's own question reads as the app asking: a plain sentence, then what it names.
  const { pushHooks, docker } = approval;
  const label = pushHooks ? PUSH_HOOKS_APPROVAL_LABEL : presentation.label;
  const canRespond = approval.responseCapability === "live";
  return (
    <div
      role="group"
      aria-label={m(label)}
      data-v2-item-type="approval_request"
      className="my-1.5 flex min-w-0 flex-col gap-2.5 rounded-sm bg-warning-surface p-3 text-xs"
      data-held-frame=""
    >
      <div className="flex min-w-0 flex-wrap items-start gap-x-2 gap-y-1">
        <div className="flex min-w-0 flex-1 items-start gap-2">
          <BrailleGlyph
            pattern={STATUS_GLYPHS.approval}
            held
            halo
            className="mt-0.5 h-4 w-auto shrink-0 text-warning-foreground"
          />
          <div className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5">
            <span className="min-w-0 font-chrome text-chrome font-semibold text-warning-foreground wrap-anywhere">
              {m(label)}
            </span>
            {approval.appName ? (
              <span className="min-w-0 truncate text-muted-foreground">{approval.appName}</span>
            ) : null}
          </div>
        </div>
        {approval.fullAccessOverride ? (
          <span className="ms-auto">
            <Popover>
              <PopoverTrigger openOnHover render={<InlineButton tone="muted" />}>
                {m(FULL_ACCESS_OVERRIDE_QUESTION)}
              </PopoverTrigger>
              <PopoverPopup
                aria-label={m(FULL_ACCESS_OVERRIDE_QUESTION)}
                tooltipStyle
                side="top"
                className="max-w-[min(22rem,calc(100vw-2rem))] whitespace-normal"
              >
                {fullAccessOverrideExplanation(approval.fullAccessOverride, m)}
              </PopoverPopup>
            </Popover>
          </span>
        ) : null}
      </div>
      {docker ? (
        <DockerApprovalQuestion detail={docker} prompt={approval.detail} thread={threadRef} />
      ) : (
        <div className="flex min-w-0 flex-col gap-2 rounded-sm border border-border bg-background px-2.5 py-2 font-chrome">
          {pushHooks ? (
            <>
              <span className="block min-w-0 text-foreground select-text! wrap-anywhere">
                {m(PUSH_HOOKS_APPROVAL_QUESTION)}
              </span>
              <PushHooksApprovalDetails pushHooks={pushHooks} />
            </>
          ) : (
            <ApprovalText
              text={approval.detail || m(presentation.label)}
              label={m(presentation.detailLabel)}
              {...(approval.requestKind === "command"
                ? {}
                : { className: "font-sans text-muted-foreground" })}
            />
          )}
        </div>
      )}
      {approval.reason ? (
        <p className="text-muted-foreground select-text wrap-anywhere">{approval.reason}</p>
      ) : null}
      {approval.responseCapability === "server" ? (
        // A view without a responder (the guest page) answers nothing, Docker included.
        docker && threadRef !== null && onRespondToApproval ? (
          <DockerApprovalActions
            thread={threadRef}
            requestId={approval.requestId}
            detail={docker}
            className="flex min-w-0 flex-wrap items-center justify-end gap-2"
          />
        ) : null
      ) : canRespond ? (
        onRespondToApproval ? (
          <div className="flex min-w-0 flex-wrap items-center justify-end gap-2">
            <ComposerPendingApprovalActions
              environmentId={activeThreadEnvironmentId}
              requestId={approval.requestId}
              disabled={!canOperateThread}
              isResponding={respondingRequestIds.includes(approval.requestId)}
              canRespond={canRespond}
              options={approval.options}
              onRespondToApproval={onRespondToApproval}
            />
          </div>
        ) : null
      ) : (
        <p className="text-warning-foreground">
          <T>Provider process is gone. Interrupt or restart the run to respond.</T>
        </p>
      )}
    </div>
  );
});
