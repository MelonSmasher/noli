import { useAtom, useAtomValue } from "@effect/atom-react";
import {
  AuthAccessWriteScope,
  type MeshControllerRole,
  type MeshPairing,
  type MeshStatus,
  meshOffersFleetSync,
} from "@noli/contracts";
import { AsyncResult } from "effect/reactivity";
import { T, useGT, Var } from "gt-react";
import { useId, useState } from "react";

import { DialogWindow } from "~/components/DialogWindow";
import { Button } from "~/components/ui/button";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "~/components/ui/dialog";
import { Radio, RadioGroup } from "~/components/ui/radio-group";
import { usePrimaryEnvironmentId } from "~/state/environments";
import { useEnvironmentScope } from "~/state/session";
import {
  Comparison,
  isIncomingPending,
  useDismissPairing,
  useMeshCommand,
  useOpenUntil,
} from "./MeshPairingRows";
import { meshPairingsSetAsideAtom, meshStatusAtomFor } from "./state";

/**
 * Asks, wherever the user is, about the oldest incoming pairing request they have not set aside,
 * and says so when it expires before they decide. Only a session that may approve subscribes to
 * Mesh status for it.
 */
export function MeshPairingPromptHost() {
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const canApprove = useEnvironmentScope(primaryEnvironmentId, AuthAccessWriteScope);
  const status = AsyncResult.getOrElse(
    useAtomValue(meshStatusAtomFor(canApprove ? primaryEnvironmentId : null)),
    () => null,
  );
  const [setAside, setSetAside] = useAtom(meshPairingsSetAsideAtom);
  const dismiss = useDismissPairing();
  const pairing = status?.pairings
    .filter(
      (candidate) =>
        (isIncomingPending(candidate) ||
          (candidate.direction === "incoming" && candidate.state === "expired")) &&
        !setAside.has(candidate.requestId),
    )
    // A live request comes before an expired notice.
    .toSorted(
      (a, b) =>
        Number(a.state === "expired") - Number(b.state === "expired") || a.expiresMs - b.expiresMs,
    )[0];
  if (status === null || pairing === undefined) return null;
  const close =
    pairing.state === "expired"
      ? () => dismiss(pairing.requestId)
      : () => setSetAside((current) => new Set([...current, pairing.requestId]));
  return (
    <DialogWindow key={pairing.requestId} onWindowClosed={close}>
      <MeshPairingPrompt status={status} pairing={pairing} onClose={close} />
    </DialogWindow>
  );
}

function MeshPairingPrompt({
  status,
  pairing,
  onClose,
}: {
  readonly status: MeshStatus;
  readonly pairing: MeshPairing;
  readonly onClose: () => void;
}) {
  const gt = useGT();
  const id = useId();
  const offersSharing = meshOffersFleetSync(status, pairing);
  const [role, setRole] = useState<MeshControllerRole>(
    offersSharing ? "control_fleet_sync" : "control",
  );
  const { pending, failure, run } = useMeshCommand();
  const openUntil = useOpenUntil();
  if (pairing.state === "expired") {
    return (
      <Dialog
        open
        onOpenChange={(open) => {
          if (!open) onClose();
        }}
      >
        <DialogPopup className="max-w-2xl">
          <DialogHeader>
            <DialogTitle>
              <T>
                <Var>{pairing.name}</Var> wants to use this machine
              </T>
            </DialogTitle>
            <DialogDescription>
              {gt`This request expired. Pair again from the other machine.`}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button size="sm" variant="outline" onClick={onClose}>
              {gt`Dismiss`}
            </Button>
          </DialogFooter>
        </DialogPopup>
      </Dialog>
    );
  }
  const options: ReadonlyArray<{
    readonly role: MeshControllerRole;
    readonly title: string;
    readonly detail: string;
  }> = [
    ...(offersSharing
      ? [
          {
            role: "control_fleet_sync" as const,
            title: gt`Full control and sharing`,
            detail: gt`It can use this machine, and the two can share settings, accounts, sign-ins and usage. Each one is shared once both machines turn it on.`,
          },
        ]
      : []),
    {
      role: "control",
      title: gt`Full control`,
      detail: gt`It can use this machine. Nothing is shared. To share later, pair again.`,
    },
    {
      role: "control_no_ssh",
      title: gt`Chat only`,
      detail: gt`It can chat with agents here. No terminals, files, previews or SSH.`,
    },
  ];

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogPopup className="max-w-2xl">
        <DialogHeader>
          <DialogTitle>
            <T>
              <Var>{pairing.name}</Var> wants to use this machine
            </T>
          </DialogTitle>
          <DialogDescription>
            {gt`Approve only if both machines show the same emoji in the same order.`}{" "}
            {openUntil(pairing)}
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
          <Comparison code={pairing.code} />
          <div className="space-y-2">
            <p id={`${id}-role`} className="font-medium text-sm">
              <T>What it may do</T>
            </p>
            <RadioGroup
              aria-labelledby={`${id}-role`}
              value={role}
              disabled={pending}
              onValueChange={(value) => setRole(value as MeshControllerRole)}
            >
              {options.map((option) => (
                <label key={option.role} className="flex items-start gap-2.5 text-sm">
                  <Radio
                    className="mt-0.5"
                    value={option.role}
                    aria-label={option.title}
                    aria-describedby={`${id}-${option.role}`}
                  />
                  <span className="flex min-w-0 flex-col gap-0.5">
                    <span className="font-medium">{option.title}</span>
                    <span id={`${id}-${option.role}`} className="text-muted-foreground text-xs">
                      {option.detail}
                    </span>
                  </span>
                </label>
              ))}
            </RadioGroup>
          </div>
          {failure ? (
            <p role="alert" className="text-destructive text-sm">
              {failure}
            </p>
          ) : null}
        </DialogPanel>
        <DialogFooter>
          <Button
            size="sm"
            variant="destructive-outline"
            disabled={pending}
            onClick={() => void run({ _tag: "rejectPairing", requestId: pairing.requestId })}
          >
            {gt`Reject`}
          </Button>
          <Button
            size="sm"
            disabled={pending}
            // Once approved, the row follows the request: its expiry opens no popup.
            onClick={() =>
              void run({ _tag: "approvePairing", requestId: pairing.requestId, role }).then(
                (approved) => {
                  if (approved) onClose();
                },
              )
            }
          >
            {gt`They match, approve`}
          </Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}
