import type { FleetReplicaView } from "@melonsmasher/noli-contracts";

/**
 * This device's Gateway fleet-sync decisions (noli#205). They change through
 * the CLI or another window as well as this panel, so the panel refreshes
 * them on its own polling cadence rather than only on Mesh status changes.
 */
export class ReplicaDecisions {
  views: FleetReplicaView[] | null = null;
  error: string | null = null;
  #key = "";

  constructor(private readonly fetch: () => Promise<FleetReplicaView[]>) {}

  /**
   * Resolves whether the shown decisions or error changed. A failure keeps
   * the last decisions and is retried on the next call.
   */
  async refresh(): Promise<boolean> {
    try {
      const next = await this.fetch();
      const key = JSON.stringify(next);
      const changed = key !== this.#key || this.error !== null;
      this.views = next;
      this.#key = key;
      this.error = null;
      return changed;
    } catch (error) {
      const message = `Fleet sync status unavailable: ${error instanceof Error ? error.message : String(error)}`;
      const changed = message !== this.error;
      this.error = message;
      return changed;
    }
  }

  /** Adopts the decisions a successful change returned. */
  accept(views: FleetReplicaView[]): void {
    this.views = views;
    this.#key = JSON.stringify(views);
    this.error = null;
  }
}

/** Describes one peer's Gateway fleet sync; access to the host itself is separate. */
export function replicaLabel(view: FleetReplicaView | undefined, error: string | null): string {
  if (!view) return error ? "Fleet sync unknown" : "Loading fleet sync…";
  // A refused peer is never shown as syncing (noli#142).
  if (view.refused) return view.basis === "outgoing_server" ? `Fleet sync off: ${view.machine_label} has not allowed this device` : "Control only: wants fleet sync, not allowed here";
  return ({
    outgoing_server: "Fleet sync on: this device also controls it",
    host_approved: "Fleet sync on: allowed here",
    controller_only: "Control only: no automatic fleet sync",
  } as Record<FleetReplicaView["basis"], string>)[view.basis];
}
