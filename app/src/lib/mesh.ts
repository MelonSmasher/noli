import type { Pairing } from "@melonsmasher/noli-contracts";
import { comparisonEmoji } from "@melonsmasher/noli-presentation/pairing";

/** Login links come only from the local helper, never discovery or a peer. */
export function tailscaleLoginUrl(value: string): string | null {
  try {
    const url = new URL(value);
    if (url.protocol !== "https:" || url.username || url.password || url.port ||
      !(url.hostname === "tailscale.com" || url.hostname.endsWith(".tailscale.com"))) return null;
    return url.href;
  } catch { return null; }
}

/**
 * Both directions require a fresh code and an explicit local comparison of its
 * emoji. A code that isn't the helper's exact form never authorizes (noli#328).
 */
export function pairingCanApprove(pairing: Pairing, now: number): boolean {
  if (pairing.expires_ms <= now) return false;
  try { comparisonEmoji(pairing.code); } catch { return false; }
  return pairing.direction === "incoming" ? pairing.state === "pending" : pairing.direction === "outgoing" && pairing.state === "approved";
}

const STATE_LABELS: Record<string, string> = {
  disabled: "Disconnected", starting: "Starting…", needs_login: "Sign-in required",
  needs_approval: "Waiting for Tailscale approval", online: "Connected", error: "Connection error",
  policy_requires_logs: "Tailnet requires flow logs",
};

/** Helper connection state for display; an unknown future state is shown as reported. */
export function meshStateLabel(state: string): string {
  return (Object.hasOwn(STATE_LABELS, state) ? STATE_LABELS[state] : undefined) ?? state;
}

/** States the helper is still moving through, polled at the fast cadence. A
 * flow-log policy refusal (`policy_requires_logs`, Mesh Core 0.2) is terminal for
 * the run: Noli never uploads Tailscale logs, and reconnecting only repeats it. */
export function meshStateSettling(state: string): boolean {
  return state === "starting" || state === "needs_login" || state === "needs_approval";
}

/**
 * One SVG path covering a pairing QR code's dark modules (`PairingHintCode.rows`,
 * `1` dark), a rectangle per run of dark modules in a row, in module units from
 * the code's top-left corner. The renderer adds the white quiet zone.
 */
export function qrModulesPath(rows: readonly string[]): string {
  let path = "";
  rows.forEach((row, y) => {
    for (const run of row.matchAll(/1+/g)) path += `M${run.index} ${y}h${run[0].length}v1h-${run[0].length}z`;
  });
  return path;
}
