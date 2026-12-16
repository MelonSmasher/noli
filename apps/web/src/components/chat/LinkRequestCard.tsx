import { useAtomValue } from "@effect/atom-react";
import {
  linkRequestAnswerInput,
  linkRequestDefaultAccess,
  linkRequestDisplay,
  linkRequestFailureMessage,
  linkRequestHint,
  linkRequestInitialMachine,
  type LinkRequestItem,
  offersMeshLinks,
} from "@noli/client-runtime/link-request";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@noli/client-runtime/state/runtime";
import type {
  AuthMcpClientAccess,
  EnvironmentId,
  OrchestrationV2ProjectedTurnItem,
} from "@noli/contracts";
import { T, useGT, useMessages, Var } from "gt-react";
import { CheckIcon, LinkIcon, MinusIcon, XIcon } from "lucide-react";
import { useState } from "react";

import { useEnvironment } from "~/state/environments";
import { peerLinkEnvironment } from "~/state/peerLinks";
import { useAtomCommand } from "~/state/use-atom-command";
import { accessConfig } from "../auth/ConnectAgentSurface";
import { LinkMachineDialog, type LinkMachineChoice } from "../settings/LinkMachineDialog";
import { Button } from "../ui/button";
import { WorkLogRow } from "./WorkLog";

/**
 * An agent's ask to link a machine: the user picks one of their paired servers and what agents
 * here may do there, or declines. Linking goes over Noli Mesh, so nothing else is asked.
 */
export function LinkRequestCard(props: {
  readonly environmentId: EnvironmentId;
  readonly item: LinkRequestItem;
  readonly visibility: OrchestrationV2ProjectedTurnItem["visibility"];
}) {
  const { item } = props;
  const messages = useMessages();
  const display = linkRequestDisplay(
    item,
    props.visibility,
    (access: AuthMcpClientAccess) => messages(accessConfig[access].label),
    messages,
  );
  if (display.kind === "pending") {
    return <PendingLinkRequest environmentId={props.environmentId} item={item} />;
  }
  const Icon =
    display.kind === "pending-elsewhere"
      ? LinkIcon
      : display.outcome === "linked"
        ? CheckIcon
        : display.outcome === "failed"
          ? XIcon
          : MinusIcon;
  return (
    <WorkLogRow
      data-v2-item-type={item.type}
      icon={<Icon className="size-3.5 text-icon-muted" aria-hidden />}
      label={display.label}
    />
  );
}

function PendingLinkRequest(props: {
  readonly environmentId: EnvironmentId;
  readonly item: LinkRequestItem;
}) {
  const { item } = props;
  const gt = useGT();
  const messages = useMessages();
  const [open, setOpen] = useState(false);
  const [declining, setDeclining] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const answer = useAtomCommand(peerLinkEnvironment.answerRequest, {
    label: "answer link request",
    reportFailure: false,
    reportDefect: false,
  });
  const canAnswer = useAtomValue(
    peerLinkEnvironment.answerRequest.permissionAtom(props.environmentId),
  );
  const environment = useEnvironment(props.environmentId);
  const meshLinks = offersMeshLinks(environment?.serverConfig);
  const machineName = environment?.entry.target.label ?? gt`that machine`;
  const hint = linkRequestHint(item);

  const send = async (choice: LinkMachineChoice | { readonly type: "decline" }) => {
    const input = linkRequestAnswerInput(
      item,
      choice.type === "link"
        ? { type: "link", target: choice.machine, access: choice.access }
        : choice.type === "use-existing"
          ? { type: "use-existing", environmentId: choice.machine.environmentId }
          : choice,
    );
    if (input === null) return gt`Could not answer the request. Try again.`;
    const result = await answer({ environmentId: props.environmentId, input });
    if (result._tag === "Success" || isAtomCommandInterrupted(result)) return null;
    return linkRequestFailureMessage(squashAtomCommandFailure(result), messages);
  };

  const decline = async () => {
    setDeclining(true);
    setError(null);
    setError(await send({ type: "decline" }).finally(() => setDeclining(false)));
  };

  return (
    <section
      data-v2-item-type={item.type}
      aria-label={gt`Link a machine`}
      className="flex min-w-0 flex-col gap-3 rounded-xl border border-border/60 bg-card p-4"
    >
      <div className="flex min-w-0 flex-col gap-1">
        <h3 className="flex items-center gap-1.5 text-sm font-medium text-foreground">
          <LinkIcon className="size-3.5 shrink-0 text-icon-muted" aria-hidden />
          <T>Link a machine to this environment</T>
        </h3>
        {item.reason.trim() ? <p className="text-sm text-muted-foreground">{item.reason}</p> : null}
      </div>
      {error !== null ? (
        <p role="alert" className="text-xs text-destructive">
          {error}
        </p>
      ) : null}
      {!canAnswer ? (
        <p className="text-xs text-muted-foreground">
          <T>
            Answer this on <Var>{machineName}</Var>: only a session on that machine can link it.
          </T>
        </p>
      ) : !meshLinks ? (
        <p className="text-xs text-muted-foreground">
          <T>
            Update <Var>{machineName}</Var> to link a machine over Noli Mesh.
          </T>
        </p>
      ) : null}
      {canAnswer ? (
        <div className="flex min-w-0 items-center justify-end gap-2">
          <Button
            type="button"
            size="sm"
            variant="ghost-muted"
            disabled={declining}
            onClick={() => void decline()}
          >
            <T>Decline</T>
          </Button>
          {meshLinks ? (
            <Button type="button" size="sm" disabled={declining} onClick={() => setOpen(true)}>
              <T>Choose machine…</T>
            </Button>
          ) : null}
        </div>
      ) : null}
      {canAnswer && meshLinks ? (
        <LinkMachineDialog
          environmentId={props.environmentId}
          open={open}
          onOpenChange={setOpen}
          {...(hint === undefined ? {} : { hint })}
          initialMachine={(machines) => linkRequestInitialMachine(item, machines)}
          initialAccess={linkRequestDefaultAccess(item)}
          offerExisting
          submit={send}
        />
      ) : null}
    </section>
  );
}
