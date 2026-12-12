// oxlint-disable effecttsgo/node-builtin-import -- X25519, HKDF and ChaCha20-Poly1305 come from node:crypto; Effect has none of them.
import * as NodeCrypto from "node:crypto";

import type * as Brand from "effect/Brand";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as FleetIdentity from "./FleetIdentity.ts";

const SEALING_KEY_SECRET = "fleet-sealing-key";
const KEY_BYTES = 32;
const NONCE_BYTES = 12;
const TAG_BYTES = 16;
// Noli's HKDF label, kept byte for byte so its Rust vectors still verify this port.
const WRAP_INFO_TAG = "noli-gw-secret-v1";
const PKCS8_PREFIX = Buffer.from("302e020100300506032b656e04220420", "hex");
const SPKI_PREFIX = Buffer.from("302a300506032b656e032100", "hex");

/**
 * Bytes that are safe on the wire: nonces, public keys and ciphertext. Plaintext never carries
 * this brand, so it cannot be put into an envelope.
 */
const SealedBytes = Schema.Uint8ArrayFromBase64.pipe(Schema.brand("FleetSealedBytes"));
type SealedBytes = typeof SealedBytes.Type;
const sealedBytes = (bytes: Uint8Array) => Uint8Array.from(bytes) as SealedBytes;
const exactBytes = (length: number) => SealedBytes.check(Schema.isBetweenLength(length, length));
/** A machine's X25519 sealing public key, as `fleet.secrets` publishes it. */
export const FleetSealingPublicKey = exactBytes(KEY_BYTES);

/** Credential plaintext. Deliberately has no schema: only `FleetSecretEnvelope` is serialisable. */
export type FleetSecretPlaintext = Uint8Array & Brand.Brand<"FleetSecretPlaintext">;
export const fleetSecretPlaintext = (bytes: Uint8Array): FleetSecretPlaintext =>
  bytes as FleetSecretPlaintext;

const VersionPart = Schema.Int.check(
  Schema.isBetween({ minimum: 0, maximum: Number.MAX_SAFE_INTEGER }),
);
export const FleetSecretVersion = Schema.Struct({ epoch: VersionPart, sequence: VersionPart });
export type FleetSecretVersion = typeof FleetSecretVersion.Type;

const FleetSealedKey = Schema.Struct({
  ephemeral: exactBytes(KEY_BYTES),
  nonce: exactBytes(NONCE_BYTES),
  ciphertext: exactBytes(KEY_BYTES + TAG_BYTES),
});

const FleetSecretRecipient = Schema.Struct({
  instanceId: Schema.String,
  sealedKey: FleetSealedKey,
});

/** A sealed credential. Carries ciphertext, nonces and public keys only. */
export const FleetSecretEnvelope = Schema.Struct({
  accountId: Schema.String,
  version: FleetSecretVersion,
  author: Schema.String,
  recipients: Schema.Array(FleetSecretRecipient).check(Schema.isMinLength(1)),
  nonce: exactBytes(NONCE_BYTES),
  ciphertext: SealedBytes.check(Schema.isMinLength(TAG_BYTES)),
});
export type FleetSecretEnvelope = typeof FleetSecretEnvelope.Type;

export class FleetSealingKeyInvalidError extends Schema.TaggedError<FleetSealingKeyInvalidError>()(
  "FleetSealingKeyInvalidError",
  { byteLength: Schema.Number },
) {
  override get message(): string {
    return `The stored fleet sealing key has ${this.byteLength} bytes, not ${KEY_BYTES}.`;
  }
}

export class FleetSecretInvalidError extends Schema.TaggedError<FleetSecretInvalidError>()(
  "FleetSecretInvalidError",
  { reason: Schema.Literals(["no-recipients", "public-key", "version"]) },
) {
  override get message(): string {
    return `The credential cannot be sealed: invalid ${this.reason}.`;
  }
}

export class FleetSecretNotRecipientError extends Schema.TaggedError<FleetSecretNotRecipientError>()(
  "FleetSecretNotRecipientError",
  {},
) {
  override get message(): string {
    return "This machine is not a recipient of the sealed credential.";
  }
}

/** Agreement or authentication failed: a wrong key, or a tampered envelope. Never says which. */
export class FleetSecretCryptoError extends Schema.TaggedError<FleetSecretCryptoError>()(
  "FleetSecretCryptoError",
  {},
) {
  override get message(): string {
    return "The sealed credential failed to decrypt.";
  }
}

/** An X25519 key pair; the private half never leaves this process. */
export interface FleetSealingKey {
  readonly privateKey: NodeCrypto.KeyObject;
  readonly publicKey: Uint8Array;
}

/** Any 32 bytes are a valid X25519 secret; the scalar is clamped when it is used. */
export const fleetSealingKey = (secret: Uint8Array): FleetSealingKey => {
  const privateKey = NodeCrypto.createPrivateKey({
    key: Buffer.concat([PKCS8_PREFIX, secret]),
    format: "der",
    type: "pkcs8",
  });
  const publicKey = Uint8Array.from(
    NodeCrypto.createPublicKey(privateKey)
      .export({ format: "der", type: "spki" })
      .subarray(SPKI_PREFIX.byteLength),
  );
  return { privateKey, publicKey };
};

// Noli encodes the associated data as a serde_json tuple; JSON.stringify writes the same bytes
// for valid Unicode strings and safe integers, and the version keys stay in this order.
const associatedData = (
  group: string,
  envelope: Pick<FleetSecretEnvelope, "accountId" | "version" | "author">,
  recipient: string,
): Buffer =>
  Buffer.from(
    JSON.stringify([
      group,
      envelope.accountId,
      { epoch: envelope.version.epoch, sequence: envelope.version.sequence },
      envelope.author,
      recipient,
    ]),
  );

const wrappingKey = (
  privateKey: NodeCrypto.KeyObject,
  peerPublic: Uint8Array,
  group: string,
  envelope: Pick<FleetSecretEnvelope, "accountId" | "version">,
  recipient: string,
): Buffer => {
  const publicKey = NodeCrypto.createPublicKey({
    key: Buffer.concat([SPKI_PREFIX, peerPublic]),
    format: "der",
    type: "spki",
  });
  // OpenSSL refuses an all-zero (non-contributory) result; the check keeps that explicit.
  const shared = NodeCrypto.diffieHellman({ privateKey, publicKey });
  if (shared.every((byte) => byte === 0)) throw new Error("Non-contributory X25519 agreement.");
  const { epoch, sequence } = envelope.version;
  const info = `${WRAP_INFO_TAG}|${group}|${envelope.accountId}|${epoch}:${sequence}|${recipient}`;
  // An empty salt is HKDF's default of HashLen zero bytes, as in Noli's `Hkdf::new(None, ..)`.
  return Buffer.from(NodeCrypto.hkdfSync("sha256", shared, Buffer.alloc(0), info, KEY_BYTES));
};

/** ChaCha20-Poly1305 with the tag appended, as the `aead` crate writes it. */
const encrypt = (key: Uint8Array, nonce: Uint8Array, plaintext: Uint8Array, aad: Buffer) => {
  const cipher = NodeCrypto.createCipheriv("chacha20-poly1305", key, nonce, {
    authTagLength: TAG_BYTES,
  });
  cipher.setAAD(aad, { plaintextLength: plaintext.byteLength });
  return Buffer.concat([cipher.update(plaintext), cipher.final(), cipher.getAuthTag()]);
};

const decrypt = (key: Uint8Array, nonce: Uint8Array, sealed: Uint8Array, aad: Buffer) => {
  if (sealed.byteLength < TAG_BYTES) throw new Error("Ciphertext is shorter than its tag.");
  const body = sealed.subarray(0, sealed.byteLength - TAG_BYTES);
  const decipher = NodeCrypto.createDecipheriv("chacha20-poly1305", key, nonce, {
    authTagLength: TAG_BYTES,
  });
  decipher.setAuthTag(sealed.subarray(body.byteLength));
  decipher.setAAD(aad, { plaintextLength: body.byteLength });
  return Buffer.concat([decipher.update(body), decipher.final()]);
};

export interface FleetSealInput {
  readonly group: string;
  readonly accountId: string;
  readonly version: FleetSecretVersion;
  readonly plaintext: FleetSecretPlaintext;
  /** Instance id to X25519 public key. */
  readonly recipients: ReadonlyMap<string, Uint8Array>;
}

/**
 * Port of Noli's `seal`. `random` exists for fixed test vectors; it is drawn in Noli's order:
 * content key, nonce, then an ephemeral key and a nonce per recipient in UTF-8 order.
 */
export const sealFleetSecret = (
  input: FleetSealInput & { readonly author: string },
  random: (bytes: number) => Uint8Array = NodeCrypto.randomBytes,
): Effect.Effect<FleetSecretEnvelope, FleetSecretInvalidError | FleetSecretCryptoError> => {
  const { epoch, sequence } = input.version;
  if (!Number.isSafeInteger(epoch) || !Number.isSafeInteger(sequence) || epoch < 0 || sequence < 0)
    return Effect.fail(new FleetSecretInvalidError({ reason: "version" }));
  if (input.recipients.size === 0)
    return Effect.fail(new FleetSecretInvalidError({ reason: "no-recipients" }));
  for (const publicKey of input.recipients.values()) {
    if (publicKey.byteLength !== KEY_BYTES)
      return Effect.fail(new FleetSecretInvalidError({ reason: "public-key" }));
  }
  const header = { accountId: input.accountId, version: input.version, author: input.author };
  return Effect.try({
    try: () => {
      const contentKey = random(KEY_BYTES);
      const nonce = random(NONCE_BYTES);
      const ciphertext = encrypt(
        contentKey,
        nonce,
        input.plaintext,
        associatedData(input.group, header, ""),
      );
      const instanceIds = [...input.recipients.keys()].sort((left, right) =>
        Buffer.compare(Buffer.from(left), Buffer.from(right)),
      );
      const recipients = instanceIds.map((instanceId) => {
        const ephemeral = fleetSealingKey(random(KEY_BYTES));
        const wrapping = wrappingKey(
          ephemeral.privateKey,
          input.recipients.get(instanceId)!,
          input.group,
          header,
          instanceId,
        );
        const keyNonce = random(NONCE_BYTES);
        return {
          instanceId,
          sealedKey: {
            ephemeral: sealedBytes(ephemeral.publicKey),
            nonce: sealedBytes(keyNonce),
            ciphertext: sealedBytes(
              encrypt(
                wrapping,
                keyNonce,
                contentKey,
                associatedData(input.group, header, instanceId),
              ),
            ),
          },
        };
      });
      contentKey.fill(0);
      return {
        ...header,
        recipients,
        nonce: sealedBytes(nonce),
        ciphertext: sealedBytes(ciphertext),
      } satisfies FleetSecretEnvelope;
    },
    catch: () => new FleetSecretCryptoError(),
  });
};

/** Port of Noli's `unseal` without the payload codec: finds `recipient`'s wrap and decrypts. */
export const openFleetSecret = (input: {
  readonly group: string;
  readonly recipient: string;
  readonly key: FleetSealingKey;
  readonly envelope: FleetSecretEnvelope;
}): Effect.Effect<FleetSecretPlaintext, FleetSecretNotRecipientError | FleetSecretCryptoError> => {
  const { group, recipient, envelope } = input;
  const entry = envelope.recipients.find((candidate) => candidate.instanceId === recipient);
  if (entry === undefined) return Effect.fail(new FleetSecretNotRecipientError());
  return Effect.try({
    try: () => {
      const wrapping = wrappingKey(
        input.key.privateKey,
        entry.sealedKey.ephemeral,
        group,
        envelope,
        recipient,
      );
      const contentKey = decrypt(
        wrapping,
        entry.sealedKey.nonce,
        entry.sealedKey.ciphertext,
        associatedData(group, envelope, recipient),
      );
      if (contentKey.byteLength !== KEY_BYTES) throw new Error("Content key has the wrong size.");
      const plaintext = decrypt(
        contentKey,
        envelope.nonce,
        envelope.ciphertext,
        associatedData(group, envelope, ""),
      );
      contentKey.fill(0);
      return fleetSecretPlaintext(plaintext);
    },
    catch: () => new FleetSecretCryptoError(),
  });
};

/** This machine's sealing key. The private half stays in the secret store; the public half is published. */
export class FleetSecrets extends Context.Service<
  FleetSecrets,
  {
    readonly publicKey: Uint8Array;
    /** Seals with this machine as the author. */
    readonly seal: (
      input: FleetSealInput,
    ) => Effect.Effect<FleetSecretEnvelope, FleetSecretInvalidError | FleetSecretCryptoError>;
    /** Opens this machine's wrap. */
    readonly open: (
      group: string,
      envelope: FleetSecretEnvelope,
    ) => Effect.Effect<FleetSecretPlaintext, FleetSecretNotRecipientError | FleetSecretCryptoError>;
  }
>()("noli/fleet/FleetSecrets") {}

const make = Effect.gen(function* () {
  const secrets = yield* ServerSecretStore.ServerSecretStore;
  const identity = yield* FleetIdentity.FleetIdentity;
  const secret = yield* secrets.getOrCreateRandom(SEALING_KEY_SECRET, KEY_BYTES);
  if (secret.byteLength !== KEY_BYTES) {
    return yield* new FleetSealingKeyInvalidError({ byteLength: secret.byteLength });
  }
  const key = fleetSealingKey(secret);
  return FleetSecrets.of({
    publicKey: key.publicKey,
    seal: Effect.fn("FleetSecrets.seal")((input: FleetSealInput) =>
      sealFleetSecret({ ...input, author: identity.author }),
    ),
    open: Effect.fn("FleetSecrets.open")((group: string, envelope: FleetSecretEnvelope) =>
      openFleetSecret({ group, recipient: identity.author, key, envelope }),
    ),
  });
});

export const layer = Layer.effect(FleetSecrets, make);
