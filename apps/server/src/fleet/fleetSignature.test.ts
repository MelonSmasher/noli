// oxlint-disable effecttsgo/node-builtin-import -- checks the RFC 8032 vector against node:crypto directly.
import { assert, it } from "@effect/vitest";
import type { FleetOperation, FleetUnsignedOperation } from "@noli/contracts";
import * as NodeCrypto from "node:crypto";
import * as Effect from "effect/Effect";

import {
  fleetAuthorOf,
  fleetPrivateKeyFromSeed,
  fleetPublicKey,
  fleetPublicKeyBytes,
  signFleetOperation,
  verifyFleetOperation,
} from "./fleetSignature.ts";

const seed = new Uint8Array(32).fill(1);
const privateKey = fleetPrivateKeyFromSeed(seed);
const publicKey = fleetPublicKey(fleetPublicKeyBytes(privateKey))!;

const unsigned: FleetUnsignedOperation = {
  id: { author: "a", seq: 1 },
  group: "fleet",
  domain: "fleet.policy",
  key: "/branchNamePrefix",
  payload: { profile: "fleet", desired: { mode: "set", value: "team" } },
  context: {},
};
const SIGNATURE =
  "2/LzAUwbnuV9v7OjKmQAI5Pt2hF0tRzjr+lrNBI++i11i+olCxMXmSZGttfPH9ADXERI807R6zI40ibZaUFJCA==";

it("derives keys from a seed as RFC 8032 does", () => {
  const rfc = fleetPrivateKeyFromSeed(
    Buffer.from("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60", "hex"),
  );
  assert.strictEqual(
    Buffer.from(fleetPublicKeyBytes(rfc)).toString("hex"),
    "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
  );
  assert.strictEqual(
    NodeCrypto.sign(null, Buffer.alloc(0), rfc).toString("hex"),
    "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
  );
  assert.strictEqual(
    Buffer.from(publicKey.bytes).toString("hex"),
    "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
  );
  assert.strictEqual(
    fleetAuthorOf(publicKey.bytes),
    "34750f98bd59fcfc946da45aaabe933be154a4b5094e1c4abf42866505f3c97e",
  );
});

it.effect("signs a known operation to a fixed signature", () =>
  Effect.gen(function* () {
    const op = yield* signFleetOperation(privateKey, unsigned);
    assert.strictEqual(op.signature, SIGNATURE);
    assert.strictEqual(op.signature.length, 88);
    assert.isTrue(yield* verifyFleetOperation(publicKey, op));
  }),
);

it.effect("every one of the 7 signed fields is authenticated", () =>
  Effect.gen(function* () {
    const op: FleetOperation = { ...unsigned, signature: SIGNATURE };
    const changed: ReadonlyArray<FleetOperation> = [
      { ...op, id: { author: "b", seq: 1 } },
      { ...op, id: { author: "a", seq: 2 } },
      { ...op, group: "other" },
      { ...op, domain: "fleet.accounts" },
      { ...op, key: "/branchNameInstructions" },
      { ...op, payload: { profile: "fleet", desired: { mode: "default" } } },
      { ...op, context: { b: 1 } },
    ];
    for (const candidate of changed) {
      assert.isFalse(yield* verifyFleetOperation(publicKey, candidate));
    }
  }),
);

it.effect("verification is strict", () =>
  Effect.gen(function* () {
    const signature = Buffer.from(SIGNATURE, "base64");
    // A padding bit the decoder would ignore.
    const loose = `${SIGNATURE.slice(0, 85)}D==`;
    assert.notStrictEqual(loose, SIGNATURE);
    assert.isFalse(yield* verifyFleetOperation(publicKey, { ...unsigned, signature: loose }));
    // S + L verifies under a lax check but is not the canonical scalar.
    const order = Buffer.from(
      "edd3f55c1a631258d69cf7a2def9de1400000000000000000000000000000010",
      "hex",
    );
    const s = signature.subarray(32);
    const sum = Buffer.alloc(32);
    let carry = 0;
    for (let index = 0; index < 32; index += 1) {
      const total = s[index]! + order[index]! + carry;
      sum[index] = total & 0xff;
      carry = total >> 8;
    }
    const malleated = Buffer.concat([signature.subarray(0, 32), sum]).toString("base64");
    assert.isFalse(yield* verifyFleetOperation(publicKey, { ...unsigned, signature: malleated }));
    // Small-order keys and R values verify forged signatures in lax implementations.
    const identity = Buffer.alloc(32);
    identity[0] = 1;
    assert.isUndefined(fleetPublicKey(identity));
    assert.isUndefined(fleetPublicKey(new Uint8Array(31)));
    const smallR = Buffer.concat([identity, Buffer.alloc(32)]).toString("base64");
    assert.isFalse(yield* verifyFleetOperation(publicKey, { ...unsigned, signature: smallR }));
  }),
);
