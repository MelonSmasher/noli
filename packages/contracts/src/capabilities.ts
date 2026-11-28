// What the capability declarations (protocol/noli-capabilities.json, shipped
// as `CAPABILITIES`) mean for a client: which commands and streams need a
// negotiated feature, and what a surface should show when the connected
// server didn't grant it. The rules are noli-wire's (`features.rs`):
//
// - A machine's `state.features` (connected) is what its server granted of
//   the features this client offered. A gated surface is usable only when its
//   feature is there; otherwise it is hidden or asks for a server update.
//   Never send a command or open a stream to find out.
// - A command or stream this contract doesn't name at all is unknown, never
//   assumed baseline.
// - A connection failure coded `server_update_required` or
//   `client_update_required` means no version in common: show the update,
//   don't offer a retry loop.

export type VersionRange = { readonly min: number; readonly max: number };

export type FeatureDeclaration = {
  /** What `hello`, the descriptor and `welcome` carry: `<family>@<version>`. */
  readonly name: string;
  readonly family: string;
  readonly version: number;
  /** `command` tags sent only with this feature. */
  readonly commands: readonly string[];
  /** `stream` tags opened only with this feature. */
  readonly streams: readonly string[];
  /** Stream item variants (`<type>.<kind>`) sent only to clients that negotiated it. */
  readonly items: readonly string[];
};

export type ContractCapabilities = {
  readonly wire_versions: VersionRange;
  readonly ui_api_versions: VersionRange;
  readonly features: readonly FeatureDeclaration[];
  readonly baseline_commands: readonly string[];
  readonly baseline_streams: readonly string[];
};

/** Whether a command, stream or family can be used on a connected server. */
export type Availability =
  /** Baseline, or its feature was granted. */
  | { readonly kind: "available" }
  /** This contract gates it behind `feature`, which the server didn't grant: update Noli on that machine. */
  | { readonly kind: "update_server"; readonly feature: string }
  /** This contract doesn't know it: only a newer app can use it. */
  | { readonly kind: "unknown" };

/** The first feature `needs` matches decides; none means this contract doesn't know it. */
function gate(capabilities: ContractCapabilities, granted: readonly string[], needs: (feature: FeatureDeclaration) => boolean): Availability {
  const feature = capabilities.features.find(needs);
  if (feature) return granted.includes(feature.name) ? { kind: "available" } : { kind: "update_server", feature: feature.name };
  return { kind: "unknown" };
}

/** Whether command `name` (its `command` tag) may be sent to a server that granted `granted`. */
export function commandAvailability(capabilities: ContractCapabilities, granted: readonly string[], name: string): Availability {
  if (capabilities.baseline_commands.includes(name)) return { kind: "available" };
  return gate(capabilities, granted, feature => feature.commands.includes(name));
}

/** Whether stream `name` (its `stream` tag) may be opened on a server that granted `granted`. */
export function streamAvailability(capabilities: ContractCapabilities, granted: readonly string[], name: string): Availability {
  if (capabilities.baseline_streams.includes(name)) return { kind: "available" };
  return gate(capabilities, granted, feature => feature.streams.includes(name));
}

/** Whether `family` (e.g. `tasks`, at the version this contract declares) is usable on a server that granted `granted`. */
export function familyAvailability(capabilities: ContractCapabilities, granted: readonly string[], family: string): Availability {
  return gate(capabilities, granted, feature => feature.family === family);
}

/**
 * Features the server implements that this contract doesn't know (from its
 * descriptor's `features`): an app update would unlock them.
 */
export function newerOnServer(capabilities: ContractCapabilities, serverFeatures: readonly string[]): string[] {
  return serverFeatures.filter(name => !capabilities.features.some(feature => feature.name === name));
}

/** Which side a `Failed` connection code asks to update, or `null` when it isn't a version mismatch. */
export function updateRequired(code: string): "server" | "app" | null {
  if (code === "server_update_required") return "server";
  if (code === "client_update_required") return "app";
  return null;
}

/**
 * Whether two declarations are the same contract: the app's pinned
 * `CAPABILITIES` and what its native library reports (`capabilities()` of the
 * mobile facade). A mismatch means the JavaScript and the native library come
 * from different contract revisions.
 */
export function sameContract(a: ContractCapabilities, b: ContractCapabilities): boolean {
  return canonical(a) === canonical(b);
}

function canonical(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`;
  if (value && typeof value === "object") {
    const entries = Object.entries(value).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
    return `{${entries.map(([key, child]) => `${JSON.stringify(key)}:${canonical(child)}`).join(",")}}`;
  }
  return JSON.stringify(value);
}
