import {
  type MeshCommand,
  type MeshPairing,
  type MeshStatus,
  meshOffersFleetSync,
} from "@noli/contracts";
import { comparisonEmoji } from "@noli/shared/meshComparison";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import { T, useGT, Var } from "gt-react";
import { type ComponentType, type ReactNode, useState } from "react";

import * as MeshApi from "./api";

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
  const gt = useGT();
  const [pending, setPending] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const run = async (command: MeshCommand) => {
    setPending(true);
    setFailure(null);
    const exit = await Effect.runPromiseExit(MeshApi.run(command));
    if (Exit.isFailure(exit)) {
      const error = Cause.squash(exit.cause);
      setFailure(error instanceof Error ? error.message : gt`Noli Mesh did not answer.`);
    }
    setPending(false);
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

const isOpen = (pairing: MeshPairing) =>
  pairing.state === "pending" || pairing.state === "approved";

function Comparison({ code }: { readonly code: string }) {
  const gt = useGT();
  const emoji = comparisonEmoji(code);
  if (emoji === null) return null;
  return (
    <ol className="mt-2 flex flex-wrap gap-x-1 gap-y-2" aria-label={gt`Comparison emoji`}>
      {emoji.map((entry, index) => (
        // The same emoji can appear twice; position is part of the comparison.
        // oxlint-disable-next-line react/no-array-index-key
        <li key={index} className="flex w-14 flex-col items-center gap-0.5">
          <span aria-hidden className="text-2xl leading-none">
            {entry.emoji}
          </span>
          <span className="text-3xs text-muted-foreground">{entry.name}</span>
        </li>
      ))}
    </ol>
  );
}

/** Open pairing requests, each with the emoji to compare and its approve or confirm actions. */
export function MeshPairingRequests({
  status,
  action,
  row: Row,
}: {
  readonly status: MeshStatus;
  readonly action: MeshAction;
  readonly row: ComponentType<MeshRowProps>;
}) {
  const gt = useGT();
  return status.pairings.filter(isOpen).map((pairing) => {
    const incomingPending = pairing.direction === "incoming" && pairing.state === "pending";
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
            ? pairing.state === "pending"
              ? gt`Approve only if both machines show the same emoji in the same order.`
              : gt`Approved. Waiting for the other machine to confirm.`
            : pairing.state === "pending"
              ? gt`Check that both machines show the same emoji, then approve on the other machine.`
              : gt`The other machine approved. Confirm that the emoji match.`
        }
        control={
          <div className="flex flex-wrap justify-end gap-2">
            {incomingPending
              ? action(gt`They match, approve full control`, {
                  _tag: "approvePairing",
                  requestId: pairing.requestId,
                  role: "control",
                })
              : null}
            {incomingPending
              ? action(gt`They match, approve chat only`, {
                  _tag: "approvePairing",
                  requestId: pairing.requestId,
                  role: "control_no_ssh",
                })
              : null}
            {incomingPending && meshOffersFleetSync(status, pairing)
              ? action(gt`They match, approve with fleet sync`, {
                  _tag: "approvePairing",
                  requestId: pairing.requestId,
                  role: "control_fleet_sync",
                })
              : null}
            {pairing.direction === "outgoing" && pairing.state === "approved"
              ? action(gt`They match, confirm`, {
                  _tag: "confirmPairing",
                  requestId: pairing.requestId,
                })
              : null}
            {action(
              pairing.direction === "incoming" ? gt`Reject` : gt`Cancel`,
              { _tag: "rejectPairing", requestId: pairing.requestId },
              true,
            )}
          </div>
        }
      >
        <Comparison code={pairing.code} />
      </Row>
    );
  });
}

/** Machines on the tailnet that are not paired and have no pairing under way, with Pair. */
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
    (pairing) => isOpen(pairing) && pairing.direction === "outgoing",
  );
  return status.peers
    .filter((peer) => !peer.paired && !outgoing.some((pairing) => pairing.peerId === peer.peerId))
    .map((peer) => (
      <Row
        key={peer.peerId}
        title={peer.name}
        description={peer.online ? gt`On your tailnet, not paired.` : gt`Offline.`}
        control={
          peer.online ? action(gt`Pair`, { _tag: "startPairing", peerId: peer.peerId }) : null
        }
      />
    ));
}
