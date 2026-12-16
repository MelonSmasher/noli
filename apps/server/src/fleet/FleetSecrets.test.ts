import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerConfig from "../config.ts";
import * as FleetIdentity from "./FleetIdentity.ts";
import * as FleetSecrets from "./FleetSecrets.ts";

const GROUP = "fleet";
const VERSION = { epoch: 3, sequence: 7 };
const hex = (bytes: Uint8Array) => Buffer.from(bytes).toString("hex");
const plaintextOf = (text: string) => FleetSecrets.fleetSecretPlaintext(Buffer.from(text));

// Byte k of the stream is (7k + 3) mod 256, the same stream fed to Noli's Rust `seal`.
const fixedRandom = () => {
  let index = 0;
  return (bytes: number) => Uint8Array.from({ length: bytes }, () => (index++ * 7 + 3) & 0xff);
};

const keyA = FleetSecrets.fleetSealingKey(new Uint8Array(32).fill(0x11));
const keyB = FleetSecrets.fleetSealingKey(new Uint8Array(32).fill(0x22));
const keyC = FleetSecrets.fleetSealingKey(new Uint8Array(32).fill(0x33));

const sealToMachines = (plaintext: string, random?: (bytes: number) => Uint8Array) =>
  FleetSecrets.sealFleetSecret(
    {
      group: GROUP,
      author: "issuer",
      accountId: "acct-1",
      version: VERSION,
      plaintext: plaintextOf(plaintext),
      // Inserted out of order: Noli iterates a BTreeMap, so the stream follows UTF-8 order.
      recipients: new Map([
        ["machine-b", keyB.publicKey],
        ["machine-a", keyA.publicKey],
      ]),
    },
    random,
  );

const openAs = (
  recipient: string,
  key: FleetSecrets.FleetSealingKey,
  envelope: FleetSecrets.FleetSecretEnvelope,
  group = GROUP,
) => FleetSecrets.openFleetSecret({ group, recipient, key, envelope });

const assertFailsWith = (exit: Exit.Exit<unknown, { readonly _tag: string }>, tag: string) => {
  assert.isTrue(Exit.isFailure(exit));
  if (Exit.isFailure(exit)) assert.include(String(exit.cause), tag);
};

const WireEnvelope = Schema.fromJsonString(FleetSecrets.FleetSecretEnvelope);
const encodeWireEnvelope = Schema.encodeEffect(WireEnvelope);
const decodeWireEnvelope = Schema.decodeEffect(WireEnvelope);

// `@ts-expect-error` fails the build if one ever compiles. Never called.
export const refusedAtCompileTime = (
  plaintext: FleetSecrets.FleetSecretPlaintext,
  envelope: FleetSecrets.FleetSecretEnvelope,
) => {
  // @ts-expect-error plaintext has no schema, so nothing can encode it for the wire
  void FleetSecrets.FleetSecretPlaintext;
  // @ts-expect-error plaintext cannot stand in for envelope ciphertext
  const leaked: FleetSecrets.FleetSecretEnvelope = { ...envelope, ciphertext: plaintext };
  return leaked;
};

it.describe("FleetSecrets sealing", () => {
  it.effect("reproduces Noli's Rust seal byte for byte", () =>
    Effect.gen(function* () {
      assert.strictEqual(
        hex(keyA.publicKey),
        "7b4e909bbe7ffe44c465a220037d608ee35897d31ef972f07f74892cb0f73f13",
      );
      assert.strictEqual(
        hex(keyB.publicKey),
        "0faa684ed28867b97f4a6a2dee5df8ce974e76b7018e3f22a1c4cf2678570f20",
      );
      const plaintext = '{"kind":"api_key","value":"vector-secret"}';
      const envelope = yield* sealToMachines(plaintext, fixedRandom());
      assert.strictEqual(hex(envelope.nonce), "e3eaf1f8ff060d141b222930");
      assert.strictEqual(
        hex(envelope.ciphertext),
        "1792ec2540bfa924516bbe324fc29de298396af03f25e32d669761734c6dfeb2ca8fe39cebaaa64869727956c1c39e49a45c64506f8f9516bf62",
      );
      assert.deepStrictEqual(
        envelope.recipients.map((recipient) => ({
          instanceId: recipient.instanceId,
          ephemeral: hex(recipient.sealedKey.ephemeral),
          nonce: hex(recipient.sealedKey.nonce),
          ciphertext: hex(recipient.sealedKey.ciphertext),
        })),
        [
          {
            instanceId: "machine-a",
            ephemeral: "ad32dd2ab49a3fe9950b9f2f81258a21177e1eb0ca076bd4a88731bcffa88d2b",
            nonce: "171e252c333a41484f565d64",
            ciphertext:
              "018b03d1ce800f60d59cd19a27ff4584d2d6c2edcfd7fadbcee92af994c155b051a360b2dfddf356020d6bb6604560eb",
          },
          {
            instanceId: "machine-b",
            ephemeral: "5268a89d213469258a1f27905d95b11edcb0a60e9f5521a2ebac7ead58edd91a",
            nonce: "4b525960676e757c838a9198",
            ciphertext:
              "c713f71eede75dc12b7b5168430d31038df0bb54f01a2469393773d94a77194fe87225d7c92b29239f56d6cab59d875e",
          },
        ],
      );
      // The envelope survives its wire encoding and still opens.
      const wire = yield* encodeWireEnvelope(envelope);
      assert.notInclude(wire, "vector-secret");
      const decoded = yield* decodeWireEnvelope(wire);
      const opened = yield* openAs("machine-b", keyB, decoded);
      assert.strictEqual(Buffer.from(opened).toString(), plaintext);
    }),
  );

  it.effect("opens for every recipient with fresh randomness", () =>
    Effect.gen(function* () {
      const envelope = yield* FleetSecrets.sealFleetSecret({
        group: GROUP,
        author: "issuer",
        accountId: "acct-1",
        version: VERSION,
        plaintext: plaintextOf("shared"),
        recipients: new Map([
          ["machine-a", keyA.publicKey],
          ["machine-b", keyB.publicKey],
          ["machine-c", keyC.publicKey],
        ]),
      });
      for (const [recipient, key] of [
        ["machine-a", keyA],
        ["machine-b", keyB],
        ["machine-c", keyC],
      ] as const) {
        const opened = yield* openAs(recipient, key, envelope);
        assert.strictEqual(Buffer.from(opened).toString(), "shared");
      }
    }),
  );

  it.effect("fails closed on a wrong recipient, tampering or a wrong version", () =>
    Effect.gen(function* () {
      const envelope = yield* sealToMachines("secret");
      const flip = <Bytes extends Uint8Array>(bytes: Bytes): Bytes => {
        const copy = Uint8Array.from(bytes);
        copy[0] = copy[0]! ^ 1;
        return copy as typeof bytes;
      };

      assertFailsWith(
        yield* Effect.exit(openAs("machine-c", keyC, envelope)),
        "FleetSecretNotRecipientError",
      );
      // A machine claiming another's wrap without its key.
      assertFailsWith(
        yield* Effect.exit(openAs("machine-a", keyC, envelope)),
        "FleetSecretCryptoError",
      );
      const tampered: ReadonlyArray<FleetSecrets.FleetSecretEnvelope> = [
        { ...envelope, ciphertext: flip(envelope.ciphertext) },
        { ...envelope, nonce: flip(envelope.nonce) },
        {
          ...envelope,
          recipients: envelope.recipients.map((recipient) => ({
            ...recipient,
            sealedKey: { ...recipient.sealedKey, ciphertext: flip(recipient.sealedKey.ciphertext) },
          })),
        },
        { ...envelope, accountId: "acct-2" },
        { ...envelope, author: "intruder" },
        { ...envelope, version: { epoch: VERSION.epoch, sequence: VERSION.sequence + 1 } },
        { ...envelope, version: { epoch: VERSION.epoch + 1, sequence: VERSION.sequence } },
      ];
      for (const altered of tampered) {
        assertFailsWith(
          yield* Effect.exit(openAs("machine-a", keyA, altered)),
          "FleetSecretCryptoError",
        );
      }
      assertFailsWith(
        yield* Effect.exit(openAs("machine-a", keyA, envelope, "other-group")),
        "FleetSecretCryptoError",
      );
      // A wrap moved to another recipient's name fails: the recipient is bound in.
      const [wrapA, wrapB] = envelope.recipients;
      const swapped = {
        ...envelope,
        recipients: [
          { instanceId: "machine-a", sealedKey: wrapB!.sealedKey },
          { instanceId: "machine-b", sealedKey: wrapA!.sealedKey },
        ],
      };
      assertFailsWith(
        yield* Effect.exit(openAs("machine-a", keyA, swapped)),
        "FleetSecretCryptoError",
      );
    }),
  );

  it.effect("refuses to seal with no recipients or a malformed key", () =>
    Effect.gen(function* () {
      const base = {
        group: GROUP,
        author: "issuer",
        accountId: "acct-1",
        version: VERSION,
        plaintext: plaintextOf("secret"),
      };
      assertFailsWith(
        yield* Effect.exit(FleetSecrets.sealFleetSecret({ ...base, recipients: new Map() })),
        "FleetSecretInvalidError",
      );
      assertFailsWith(
        yield* Effect.exit(
          FleetSecrets.sealFleetSecret({
            ...base,
            recipients: new Map([["machine-a", new Uint8Array(31)]]),
          }),
        ),
        "FleetSecretInvalidError",
      );
      // A small-order point gives an all-zero agreement.
      assertFailsWith(
        yield* Effect.exit(
          FleetSecrets.sealFleetSecret({
            ...base,
            recipients: new Map([["machine-a", new Uint8Array(32)]]),
          }),
        ),
        "FleetSecretCryptoError",
      );
    }),
  );
});

it.layer(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer))("FleetSecrets.layer", (it) => {
  it.effect("keeps the machine key across store reloads", () =>
    Effect.gen(function* () {
      const fileSystem = yield* FileSystem.FileSystem;
      const baseDir = yield* fileSystem.realPath(
        yield* fileSystem.makeTempDirectoryScoped({ prefix: "noli-fleet-secrets-test-" }),
      );
      const load = Effect.gen(function* () {
        return {
          secrets: yield* FleetSecrets.FleetSecrets,
          author: (yield* FleetIdentity.FleetIdentity).author,
        };
      }).pipe(
        Effect.provide(
          FleetSecrets.layer.pipe(
            Layer.provideMerge(FleetIdentity.layerFromSeed(new Uint8Array(32).fill(7))),
            Layer.provide(ServerSecretStore.layer),
            Layer.provide(ServerConfig.layerTest(process.cwd(), baseDir)),
          ),
        ),
      );
      const first = yield* load;
      const second = yield* load;
      assert.strictEqual(hex(second.secrets.publicKey), hex(first.secrets.publicKey));

      const envelope = yield* first.secrets.seal({
        group: GROUP,
        accountId: "acct-1",
        version: VERSION,
        plaintext: plaintextOf("across restarts"),
        recipients: new Map([
          ["machine-a", keyA.publicKey],
          [first.author, first.secrets.publicKey],
        ]),
      });
      assert.strictEqual(envelope.author, first.author);
      const opened = yield* second.secrets.open(GROUP, envelope);
      assert.strictEqual(Buffer.from(opened).toString(), "across restarts");
    }).pipe(Effect.scoped),
  );
});
