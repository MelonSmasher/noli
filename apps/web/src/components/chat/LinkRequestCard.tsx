import { useAtomValue } from "@effect/atom-react";
import {
  controllerLinkMachine,
  linkRequestAnswerInput,
  linkRequestDefaultAccess,
  linkRequestDisplay,
  linkRequestFailureMessage,
  linkRequestHint,
  linkRequestInitialMachine,
  type LinkRequestItem,
  offersControllerLinkAnswers,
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
import { localEnvironmentIdAtom } from "~/state/primaryEnvironment";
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
  const environment = useEnvironment(props.environmentId);
  const local = useEnvironment(useAtomValue(localEnvironmentIdAtom));
  const meshLinks = offersMeshLinks(environment?.serverConfig);
  // A server without it takes every answer, decline included, only from someone who may link.
  const controllerAnswers = offersControllerLinkAnswers(environment?.serverConfig);
  const machineName = environment?.entry.target.label ?? gt`that machine`;
  const hint = linkRequestHint(item);
  const permission = peerLinkEnvironment.answerRequest.permissionAtom;
  // May link any machine: someone who manages access here.
  const isOwner = useAtomValue(permission(props.environmentId));
  const declinePermitted = useAtomValue(
    permission(props.environmentId, { answer: { type: "decline" } }),
  );
  const linkSelfPermitted = useAtomValue(
    permission(props.environmentId, { answer: { type: "link-controller" } }),
  );
  const canDecline = controllerAnswers ? declinePermitted : isOwner;
  // Reached over this machine's Mesh with full control: it may link itself, and no other.
  const self =
    !isOwner && controllerAnswers && linkSelfPermitted
      ? controllerLinkMachine({ thread: environment, local })
      : null;

  const send = async (
    choice:
      | LinkMachineChoice
      | { readonly type: "link-controller"; readonly access: AuthMcpClientAccess }
      | { readonly type: "decline" },
  ) => {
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
    return linkRequestFailureMessage(squashAtomCommandFailure(result), messages, machineName);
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
      {isOwner ? (
        meshLinks ? null : (
          <p className="text-xs text-muted-foreground">
            <T>
              Update <Var>{machineName}</Var> to link a machine over Noli Mesh.
            </T>
          </p>
        )
      ) : self !== null ? null : controllerAnswers ? (
        <p className="text-xs text-muted-foreground">
          <T>
            Answer this on <Var>{machineName}</Var>, or open this thread from the machine you want
            to link.
          </T>
        </p>
      ) : (
        <p className="text-xs text-muted-foreground">
          <T>
            Answer this on <Var>{machineName}</Var>: only a session on that machine can link it.
          </T>
        </p>
      )}
      {canDecline || self !== null ? (
        <div className="flex min-w-0 items-center justify-end gap-2">
          {canDecline ? (
            <Button
              type="button"
              size="sm"
              variant="ghost-muted"
              disabled={declining}
              onClick={() => void decline()}
            >
              <T>Decline</T>
            </Button>
          ) : null}
          {(isOwner && meshLinks) || self !== null ? (
            <Button type="button" size="sm" disabled={declining} onClick={() => setOpen(true)}>
              {self === null ? (
                <T>Choose machine…</T>
              ) : (
                <T>
                  Link <Var>{self.label}</Var>…
                </T>
              )}
            </Button>
          ) : null}
        </div>
      ) : null}
      {isOwner && meshLinks ? (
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
      ) : self !== null ? (
        <LinkMachineDialog
          environmentId={props.environmentId}
          open={open}
          onOpenChange={setOpen}
          machines={[self]}
          initialMachine={() => self.environmentId}
          initialAccess={linkRequestDefaultAccess(item)}
          offerExisting={false}
          note={
            <p className="text-xs text-muted-foreground">
              <T>
                Agents on <Var>{machineName}</Var> will work on <Var>{self.label}</Var>. An existing
                link keeps its access.
              </T>
            </p>
          }
          // Only this machine: the answer names none, so the server links the one it came from.
          submit={(choice) =>
            send({
              type: "link-controller",
              access: choice.type === "link" ? choice.access : linkRequestDefaultAccess(item),
            })
          }
        />
      ) : null}
    </section>
  );
}
