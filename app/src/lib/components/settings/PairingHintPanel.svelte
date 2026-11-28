<script lang="ts">
  import type { PairingHintCode } from "@melonsmasher/noli-contracts";
  import { qrModulesPath } from "$lib/mesh";

  // This device's pairing QR code (noli#27). It only lets a phone preselect this device;
  // pairing still needs the phone's request, the emoji comparison and approval here.
  // Black on white in both themes: phone scanners expect dark modules on a light quiet zone.
  let { code }: { code: PairingHintCode } = $props();
  const side = $derived(code.rows.length + 8);
  const path = $derived(qrModulesPath(code.rows));
  const until = $derived(new Date(code.hint.expires_ms).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" }));
</script>

<figure class="pairing-hint">
  <svg class="qr" viewBox={`-4 -4 ${side} ${side}`} role="img" aria-label={`Pairing QR code for ${code.hint.name}`} shape-rendering="crispEdges">
    <rect x="-4" y="-4" width={side} height={side} fill="#fff" />
    <path d={path} fill="#000" />
  </svg>
  <figcaption>
    <p>Scan in Noli Mobile, compare the emoji, then approve the request under <strong>Pairing requests</strong>.</p>
    <p class="muted">The code grants no access by itself. Valid until {until}.</p>
  </figcaption>
</figure>

<style>
  .pairing-hint { display: flex; flex-wrap: wrap; align-items: center; gap: 16px; margin: 10px 0 0; }
  .qr { width: 200px; height: 200px; flex: none; border-radius: 6px; }
  figcaption { flex: 1 1 220px; display: flex; flex-direction: column; gap: 8px; }
  figcaption p { margin: 0; font-size: var(--fs-sm); line-height: 1.5; }
</style>
