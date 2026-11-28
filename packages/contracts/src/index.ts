// The Noli client contract: TypeScript types generated from
// protocol/noli-client.schema.json, plus the hashes and capability
// declarations that identify the exact contract revision, what those
// declarations mean for a client (capabilities.ts), and the decoder for the
// pairing hint a pairing QR code carries (pairing-hint.ts).
export type * from "./generated/client-api";
export { CAPABILITIES, CLIENT_SCHEMA, SCHEMA_SHA256 } from "./generated/manifest";
export {
  commandAvailability,
  familyAvailability,
  newerOnServer,
  sameContract,
  streamAvailability,
  updateRequired,
  type Availability,
  type ContractCapabilities,
  type FeatureDeclaration,
  type VersionRange,
} from "./capabilities";
export {
  decodePairingHint,
  PAIRING_HINT_CLOCK_SKEW_MS,
  PAIRING_HINT_LIFETIME_MS,
  PAIRING_HINT_MAX_BYTES,
  PAIRING_HINT_NAME_MAX_CHARS,
  PAIRING_HINT_VERSION,
  type DecodedPairingHint,
  type PairingHintProblem,
} from "./pairing-hint";
