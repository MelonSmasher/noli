import type { MachineView, OmpUpdate } from "@melonsmasher/noli-contracts";
import type { DesktopUpdateView } from "../../src/lib/desktop-update";

export const updatesFeature = "provider_cli_updates@1";
export const offersFeature = "provider_cli_update_offers@1";

export function machine(id: string, label: string, features = [updatesFeature, offersFeature]): MachineView {
  return {
    machine: { id, label, hostname: label, transport: { kind: "mesh", instance_id: id } },
    state: { state: "connected", features },
  } as MachineView;
}

export function offer(id: string, version: string, sdk_version: string | null = null, fields: Partial<OmpUpdate> = {}) {
  return {
    checking: false, updating: false, phase: null, checked_ms: 100, error: null, error_kind: null,
    current_version: "1.0", available_version: version, can_update: true,
    offer: { id, version, sdk_version }, ...fields,
  } satisfies OmpUpdate;
}

export function desktopOffer(version: string, selfInstall = true): DesktopUpdateView {
  return {
    current_version: "0.1.0", install: selfInstall ? { kind: "self", requires_admin: false } : { kind: "managed", reason: "Update Noli through Flatpak." },
    checked_ms: 100, checking: false, check_error: null, operation: null, failure: null, recovery: null, completed: null,
    offer: { id: version, version, tag: `v${version}`, self_install: selfInstall, published_ms: 100,
      release_url: `https://github.com/MelonSmasher/noli/releases/tag/v${version}` },
  };
}
