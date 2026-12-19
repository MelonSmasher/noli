import { encodeMeshPairingHint, MESH_PAIRING_HINT_LIFETIME_MS } from "@noli/contracts";
import { T, useGT } from "gt-react";
import { type ComponentType, useEffect, useState } from "react";

import { Button } from "~/components/ui/button";
import { QRCodeSvg } from "~/components/ui/qr-code";
import { useClientSettings } from "~/hooks/useSettings";
import { formatShortTimestamp } from "~/timestampFormat";
import type { MeshRowProps } from "./MeshPairingRows";

interface ShownHint {
  readonly payload: string;
  readonly expiresMs: number;
}

/**
 * "Pair a phone": the QR pairing hint for Noli Mobile, shown on request and gone at its expiry. It
 * only names this machine; the phone still compares the emoji, and this machine still approves.
 */
export function MeshPairingHintRow({
  instanceId,
  row: Row,
}: {
  readonly instanceId: string;
  readonly row: ComponentType<MeshRowProps>;
}) {
  const gt = useGT();
  const timestampFormat = useClientSettings((settings) => settings.timestampFormat);
  const [shown, setShown] = useState<ShownHint | null>(null);
  const [expired, setExpired] = useState(false);

  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- one timer to the code's expiry while the page is visible, so an expired code never stays on screen
  useEffect(() => {
    if (shown === null) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const follow = () => {
      clearTimeout(timer);
      timer = undefined;
      if (document.visibilityState !== "visible") return;
      const left = shown.expiresMs - Date.now();
      if (left <= 0) setExpired(true);
      else timer = setTimeout(follow, left);
    };
    follow();
    document.addEventListener("visibilitychange", follow);
    return () => {
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", follow);
    };
  }, [shown]);

  const show = () => {
    const now = Date.now();
    const payload = encodeMeshPairingHint(instanceId, now);
    if (payload === null) return;
    setExpired(false);
    setShown({ payload, expiresMs: now + MESH_PAIRING_HINT_LIFETIME_MS });
  };
  const hide = () => {
    setShown(null);
    setExpired(false);
  };
  const visible = shown !== null && !expired;
  const time =
    shown === null
      ? ""
      : formatShortTimestamp(new Date(shown.expiresMs).toISOString(), timestampFormat);

  return (
    <Row
      title={gt`Pair a phone`}
      description={
        expired
          ? gt`That code expired. Show a new one to pair a phone.`
          : gt`Show a code for Noli Mobile to scan when it pairs a machine. It only names this machine: compare the emoji on both screens before you approve the phone here.`
      }
      control={
        visible ? (
          <Button size="sm" variant="outline" onClick={hide}>
            <T>Hide code</T>
          </Button>
        ) : (
          <Button size="sm" variant="outline" onClick={show}>
            {expired ? <T>Show a new code</T> : <T>Show code</T>}
          </Button>
        )
      }
    >
      {visible ? (
        <div className="flex flex-col items-start gap-2 pb-2">
          <QRCodeSvg
            value={shown.payload}
            size={192}
            level="M"
            marginSize={4}
            title={gt`Pairing code for Noli Mobile`}
          />
          <p className="text-muted-foreground text-xs">{gt`Valid until ${{ time }}.`}</p>
        </div>
      ) : null}
    </Row>
  );
}
