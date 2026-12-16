import { useAtomValue } from "@effect/atom-react";
import type {
  EnvironmentId,
  ThreadId,
  ThreadReferenceId,
  ThreadReferenceState,
} from "@noli/contracts";
import { useGT } from "gt-react";
import { RadioIcon } from "lucide-react";
import { use, useRef, useState } from "react";

import { TimelineRowCtx } from "~/components/chat/timelineRowContext";
import { Button } from "~/components/ui/button";
import { Popover, PopoverPopup, PopoverTitle, PopoverTrigger } from "~/components/ui/popover";
import { Spinner } from "~/components/ui/spinner";
import { useAtomCommand } from "~/state/use-atom-command";
import { referenceableEnvironmentsAtom, threadReferenceCommands } from "./atoms";

/** Whether a thread on `sourceEnvironmentId` can be referenced live from one on `environmentId`. */
export function useThreadReferenceable(
  environmentId: EnvironmentId | null,
  sourceEnvironmentId: EnvironmentId,
): boolean {
  return useAtomValue(referenceableEnvironmentsAtom(environmentId)).has(sourceEnvironmentId);
}

/**
 * The live reference a sent message carries: its state, asked only while the details are open,
 * and a way to revoke it. Renders nothing for a record without one.
 */
export function ThreadReferenceStatus(props: { referenceId: ThreadReferenceId | undefined }) {
  const { threadRef } = use(TimelineRowCtx);
  if (props.referenceId === undefined || threadRef === null) return null;
  return (
    <ConnectedThreadReferenceStatus
      environmentId={threadRef.environmentId}
      threadId={threadRef.threadId}
      referenceId={props.referenceId}
    />
  );
}

function ConnectedThreadReferenceStatus(props: {
  environmentId: EnvironmentId;
  threadId: ThreadId;
  referenceId: ThreadReferenceId;
}) {
  const canRead = useAtomValue(threadReferenceCommands.status.permissionAtom(props.environmentId));
  const canRevoke = useAtomValue(
    threadReferenceCommands.revoke.permissionAtom(props.environmentId),
  );
  const status = useAtomCommand(threadReferenceCommands.status, { reportFailure: false });
  const revoke = useAtomCommand(threadReferenceCommands.revoke, { reportFailure: false });
  if (!canRead) return null;
  const target = {
    environmentId: props.environmentId,
    input: { threadId: props.threadId, referenceId: props.referenceId },
  };
  return (
    <ThreadReferenceStatusView
      loadState={async () => {
        const result = await status(target);
        return result._tag === "Success" ? result.value.state : "unavailable";
      }}
      revoke={canRevoke ? async () => (await revoke(target))._tag === "Success" : undefined}
    />
  );
}

const REVOCABLE: Record<ThreadReferenceState, boolean> = {
  pending: true,
  active: true,
  unavailable: true,
  revoked: false,
  expired: false,
};

export function ThreadReferenceStatusView(props: {
  loadState: () => Promise<ThreadReferenceState>;
  /** Resolves whether the reference was revoked; absent without permission to revoke. */
  revoke: (() => Promise<boolean>) | undefined;
}) {
  const gt = useGT();
  const [state, setState] = useState<ThreadReferenceState | null>(null);
  const [revoking, setRevoking] = useState(false);
  // Only the latest ask while open may show; closing drops the one in flight.
  const ask = useRef(0);
  const load = () => {
    const id = ++ask.current;
    setState(null);
    void props.loadState().then((next) => {
      if (ask.current === id) setState(next);
    });
  };
  const stateText = {
    pending: gt`Live access is pending until this message is sent`,
    active: gt`Live read access is available`,
    revoked: gt`Live access was revoked`,
    expired: gt`Live access expired`,
    unavailable: gt`Live access is unavailable`,
  };
  const revokeReference = props.revoke;
  return (
    <Popover
      onOpenChange={(open) => {
        if (open) load();
        else ask.current += 1;
      }}
    >
      <PopoverTrigger
        render={
          <Button type="button" size="icon-xs" variant="ghost" aria-label={gt`Live access`} />
        }
      >
        <RadioIcon />
      </PopoverTrigger>
      <PopoverPopup side="top" width="sm" padding="compact">
        <PopoverTitle className="sr-only">{gt`Live access`}</PopoverTitle>
        <div className="flex flex-col items-start gap-2 px-3 text-sm">
          {state === null ? <Spinner size="sm" tone="muted" /> : <p>{stateText[state]}</p>}
          {revokeReference !== undefined && state !== null && REVOCABLE[state] ? (
            <Button
              type="button"
              size="xs"
              variant="destructive-outline"
              disabled={revoking}
              onClick={async () => {
                setRevoking(true);
                const revoked = await revokeReference();
                setRevoking(false);
                if (revoked) {
                  ask.current += 1;
                  setState("revoked");
                } else {
                  load();
                }
              }}
            >
              {revoking ? gt`Revoking…` : gt`Revoke live access`}
            </Button>
          ) : null}
        </div>
      </PopoverPopup>
    </Popover>
  );
}
