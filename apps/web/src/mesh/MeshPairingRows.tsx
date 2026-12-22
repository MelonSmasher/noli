import { useAtomSet } from "@effect/atom-react";
import { thrownErrorMessage } from "@noli/client-runtime/errors";
import type { MeshCommand, MeshPairing, MeshStatus } from "@noli/contracts";
import { comparisonEmoji } from "@noli/shared/meshComparison";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import { getMessages, msg, T, useGT, Var } from "gt-react";
import { type ComponentType, type ReactNode, useState } from "react";

import { Button, type ButtonSize } from "~/components/ui/button";
import { useClientSettings } from "~/hooks/useSettings";
import { cn } from "~/lib/utils";
import { formatShortTimestamp } from "~/timestampFormat";
import * as MeshApi from "./api";
import { meshPairingsDismissedAtom, meshPairingsSetAsideAtom } from "./state";

/** One row as the surface showing Mesh lays it out: Settings rows, or the Welcome page's. */
export interface MeshRowProps {
  readonly title: ReactNode;
  readonly description: ReactNode;
  readonly control: ReactNode;
  readonly children?: ReactNode;
}

type MeshAction = (label: string, command: MeshCommand, destructive?: boolean) => ReactNode;

/** Runs Mesh commands one at a time and keeps the last failure to show. */
export function useMeshCommand() {
  const [pending, setPending] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const run = async (command: MeshCommand, onSuccess?: () => void) => {
    setPending(true);
    setFailure(null);
    const exit = await Effect.runPromiseExit(MeshApi.run(command));
    if (Exit.isFailure(exit)) {
      const m = await getMessages();
      setFailure(
        thrownErrorMessage(Cause.squash(exit.cause), m) ?? m(msg("Noli Mesh did not answer.")),
      );
    }
    setPending(false);
    if (Exit.isSuccess(exit)) onSuccess?.();
  };
  return { pending, failure, run };
}

/** What this machine's Mesh helper is doing, in a sentence. */
export function useDescribeMeshState() {
  const gt = useGT();
  return (status: MeshStatus) => {
    switch (status.state) {
      case "online":
        return gt`Online. Other machines see this one as ${status.name}.`;
      case "needs_login":
        return gt`Sign in to Tailscale to join your tailnet.`;
      case "starting":
        return gt`Starting…`;
      case "disabled":
        return gt`Off. Turn it on to reach your other machines and let them reach this one.`;
      default:
        return status.error ?? gt`Noli Mesh stopped with an error.`;
    }
  };
}

const isShown = (pairing: MeshPairing) =>
  pairing.state === "pending" || pairing.state === "approved" || pairing.state === "expired";

/** An incoming request waiting for this machine's decision, which the pairing prompt asks for. */
export const isIncomingPending = (pairing: MeshPairing) =>
  pairing.direction === "incoming" && pairing.state === "pending";

/** "Open until 14:52.": a fixed time needs no timer. */
export function useOpenUntil() {
  const gt = useGT();
  const timestampFormat = useClientSettings((settings) => settings.timestampFormat);
  return (pairing: MeshPairing) => {
    const time = formatShortTimestamp(new Date(pairing.expiresMs).toISOString(), timestampFormat);
    return gt`Open until ${{ time }}.`;
  };
}

/** Removes an expired request from the prompt and the rows. */
export function useDismissPairing() {
  const setDismissed = useAtomSet(meshPairingsDismissedAtom);
  return (requestId: string) => setDismissed((current) => new Set([...current, requestId]));
}

// The same shape on both machines, 6 over a centred 5. Where the longest name ("Headphones")
// would not fit a sixth of the width, 4, 4 and a centred 3.
export function Comparison({ code }: { readonly code: string }) {
  const gt = useGT();
  const emoji = comparisonEmoji(code);
  if (emoji === null) return null;
  return (
    <div className="@container w-full max-w-2xl">
      <ol
        className="grid grid-cols-24 gap-y-1 rounded-lg border border-border/60 bg-muted/40 p-2 @min-[30rem]:p-3"
        aria-label={gt`Comparison emoji`}
      >
        {emoji.map((entry, index) => (
          <li
            // The same emoji can appear twice; position is part of the comparison.
            // oxlint-disable-next-line react/no-array-index-key
            key={index}
            className={cn(
              "col-span-6 flex min-w-0 flex-col items-center gap-1 px-0.5 py-1 @min-[30rem]:col-span-4",
              index === 6 && "@min-[30rem]:col-start-3",
              index === 8 && "col-start-4",
            )}
          >
            <span
              aria-hidden
              className="text-3xl leading-9 @min-[34rem]:text-4xl @min-[34rem]:leading-10"
            >
              {entry.emoji}
            </span>
            {/* Mac and Linux draw these differently, so the name is what gets compared. */}
            <span className="max-w-full text-center text-2xs leading-tight wrap-break-word text-foreground @min-[30rem]:text-xs">
              {entry.name}
            </span>
          </li>
        ))}
      </ol>
    </div>
  );
}

/**
 * Open pairing requests. One waiting for this machine's decision gets Review, which opens its
 * prompt; the others show the emoji to compare and their confirm or cancel actions.
 */
export function MeshPairingRequests({
  status,
  action,
  canReview,
  buttonSize,
  row: Row,
}: {
  readonly status: MeshStatus;
  readonly action: MeshAction;
  readonly canReview: boolean;
  readonly buttonSize: ButtonSize;
  readonly row: ComponentType<MeshRowProps>;
}) {
  const gt = useGT();
  const setSetAside = useAtomSet(meshPairingsSetAsideAtom);
  const openUntil = useOpenUntil();
  const dismiss = useDismissPairing();
  return status.pairings.filter(isShown).map((pairing) => {
    if (pairing.state === "expired") {
      const canPairAgain =
        pairing.direction === "outgoing" &&
        status.peers.some((peer) => peer.peerId === pairing.peerId && peer.online && !peer.paired);
      return (
        <Row
          key={pairing.requestId}
          title={
            pairing.direction === "incoming" ? (
              <T>
                <Var>{pairing.name}</Var> wants to use this machine
              </T>
            ) : (
              <T>
                Pairing with <Var>{pairing.name}</Var>
              </T>
            )
          }
          description={
            pairing.direction === "incoming"
              ? gt`This request expired. Pair again from the other machine.`
              : gt`This request expired.`
          }
          control={
            <div className="flex flex-wrap justify-end gap-2">
              {canPairAgain
                ? action(gt`Pair`, { _tag: "startPairing", peerId: pairing.peerId })
                : null}
              <Button
                size={buttonSize}
                variant="outline"
                onClick={() => dismiss(pairing.requestId)}
              >
                {gt`Dismiss`}
              </Button>
            </div>
          }
        />
      );
    }
    if (isIncomingPending(pairing)) {
      return (
        <Row
          key={pairing.requestId}
          title={
            <T>
              <Var>{pairing.name}</Var> wants to use this machine
            </T>
          }
          description={`${gt`Approve only if both machines show the same emoji in the same order.`} ${openUntil(pairing)}`}
          control={
            <Button
              size={buttonSize}
              variant="outline"
              disabled={!canReview}
              onClick={() =>
                setSetAside((current) => {
                  const next = new Set(current);
                  next.delete(pairing.requestId);
                  return next;
                })
              }
            >
              {gt`Review`}
            </Button>
          }
        />
      );
    }
    return (
      <Row
        key={pairing.requestId}
        title={
          pairing.direction === "incoming" ? (
            <T>
              <Var>{pairing.name}</Var> wants to use this machine
            </T>
          ) : (
            <T>
              Pairing with <Var>{pairing.name}</Var>
            </T>
          )
        }
        description={`${
          pairing.direction === "incoming"
            ? gt`Approved. Waiting for the other machine to confirm.`
            : pairing.state === "pending"
              ? gt`Check that both machines show the same emoji, then approve on the other machine.`
              : gt`The other machine approved. Confirm that the emoji match.`
        } ${openUntil(pairing)}`}
        // The actions sit under the emoji: beside the text, buttons leave it a one-word column.
        control={null}
      >
        <div className="mt-3 space-y-3 pb-3">
          <Comparison code={pairing.code} />
          <div className="flex flex-wrap items-center gap-2">
            {pairing.direction === "outgoing" && pairing.state === "approved"
              ? action(gt`They match, confirm`, {
                  _tag: "confirmPairing",
                  requestId: pairing.requestId,
                })
              : null}
            <span className="ms-auto">
              {action(
                pairing.direction === "incoming" ? gt`Reject` : gt`Cancel`,
                { _tag: "rejectPairing", requestId: pairing.requestId },
                true,
              )}
            </span>
          </div>
        </div>
      </Row>
    );
  });
}

/**
 * Machines available to pair now: online, not paired and with no pairing shown. A machine
 * seen once but never paired is not listed while it is away.
 */
export function MeshPeerRows({
  status,
  action,
  row: Row,
}: {
  readonly status: MeshStatus;
  readonly action: MeshAction;
  readonly row: ComponentType<MeshRowProps>;
}) {
  const gt = useGT();
  const outgoing = status.pairings.filter(
    (pairing) => isShown(pairing) && pairing.direction === "outgoing",
  );
  return status.peers
    .filter(
      (peer) =>
        peer.online && !peer.paired && !outgoing.some((pairing) => pairing.peerId === peer.peerId),
    )
    .map((peer) => (
      <Row
        key={peer.peerId}
        title={peer.name}
        description={gt`On your tailnet, not paired.`}
        control={action(gt`Pair`, { _tag: "startPairing", peerId: peer.peerId })}
      />
    ));
}
