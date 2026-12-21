import { describe, expect, it } from "@effect/vitest";
import * as Exit from "effect/Exit";

import {
  FLEET_MAX_PAGE_OPS,
  type FleetOperation,
  canonicalJson,
  decodeFleetEnvelope,
  decodeFleetOperation,
  decodeFleetPolicyValue,
  fleetMembersStatementOf,
  fleetOperationCapabilities,
  fleetPageWithinLimits,
  fleetSignableBytes,
} from "./fleet.ts";

const op: FleetOperation = {
  id: { author: "a", seq: 1 },
  group: "fleet",
  domain: "fleet.policy",
  key: "/branchNamePrefix",
  payload: { profile: "fleet", desired: { mode: "set", value: "team" } },
  context: {},
  signature: `${"A".repeat(86)}==`,
};

const envelope = {
  protocol: 1,
  group: "fleet",
  sender: "a",
  frontier: { "fleet.policy": { a: 1 } },
  authors: { "fleet.policy": ["a"] },
  operations: [op],
  more: false,
};

describe("canonical JSON", () => {
  it("sorts keys by UTF-8 bytes at every depth, without whitespace", () => {
    expect(canonicalJson({ b: 1, a: { d: [true, null], c: "x" } })).toBe(
      '{"a":{"c":"x","d":[true,null]},"b":1}',
    );
    // UTF-16 order would put the astral key first.
    expect(canonicalJson({ "\u{1F600}": 1, "\uFFFF": 2, é: 3, z: 4 })).toBe(
      '{"z":4,"é":3,"\uFFFF":2,"\u{1F600}":1}',
    );
    expect(canonicalJson(['\u0001\n"\\/', -0, 9007199254740991])).toBe(
      '["\\u0001\\n\\"\\\\/",0,9007199254740991]',
    );
  });

  it("refuses values it cannot sign the same way everywhere", () => {
    for (const value of [1.5, 2 ** 53, Number.NaN, "\uD800", { a: undefined }, new Map()]) {
      expect(() => canonicalJson(value)).toThrow();
    }
  });

  it("signs the 7-element tuple under the fork's own tag", () => {
    expect(new TextDecoder().decode(fleetSignableBytes(op))).toBe(
      '["noli.fleet.replica.v1",{"author":"a","seq":1},"fleet","fleet.policy","/branchNamePrefix",{"desired":{"mode":"set","value":"team"},"profile":"fleet"},{}]',
    );
  });
});

describe("fleet codecs", () => {
  it("accepts a well-formed operation and envelope", () => {
    expect(Exit.isSuccess(decodeFleetOperation(op))).toBe(true);
    expect(Exit.isSuccess(decodeFleetEnvelope(envelope))).toBe(true);
  });

  it("refuses unknown properties at every depth", () => {
    expect(Exit.isFailure(decodeFleetOperation({ ...op, extra: 1 }))).toBe(true);
    expect(Exit.isFailure(decodeFleetOperation({ ...op, id: { ...op.id, extra: 1 } }))).toBe(true);
    expect(Exit.isFailure(decodeFleetEnvelope({ ...envelope, extra: 1 }))).toBe(true);
    expect(
      Exit.isFailure(
        decodeFleetPolicyValue({ profile: "fleet", desired: { mode: "default", value: 1 } }),
      ),
    ).toBe(true);
  });

  it("enforces identifiers, sequences, keys, contexts and signatures", () => {
    const invalid: ReadonlyArray<unknown> = [
      { ...op, id: { author: "a b", seq: 1 } },
      { ...op, id: { author: "x".repeat(257), seq: 1 } },
      { ...op, id: { author: "a", seq: 0 } },
      { ...op, id: { author: "a", seq: 2 ** 53 } },
      { ...op, group: "" },
      { ...op, domain: "gateway.policy" },
      { ...op, key: "" },
      { ...op, key: "é".repeat(513) },
      { ...op, context: { a: 1 } },
      { ...op, payload: { value: 0.5 } },
      { ...op, signature: "A".repeat(88) },
    ];
    for (const value of invalid) expect(Exit.isFailure(decodeFleetOperation(value))).toBe(true);
    const tooManyAuthors = Object.fromEntries(
      Array.from({ length: 1025 }, (_, index) => [`b${index}`, 1]),
    );
    expect(Exit.isFailure(decodeFleetOperation({ ...op, context: tooManyAuthors }))).toBe(true);
  });

  it("accepts only fleet and machine profiles", () => {
    const desired = { mode: "inherit" };
    expect(Exit.isSuccess(decodeFleetPolicyValue({ profile: "machine:m-1", desired }))).toBe(true);
    expect(Exit.isFailure(decodeFleetPolicyValue({ profile: "machine:", desired }))).toBe(true);
    expect(Exit.isFailure(decodeFleetPolicyValue({ profile: "/home/x", desired }))).toBe(true);
  });

  it("refuses envelopes over the page limits or with mismatched offers", () => {
    expect(Exit.isFailure(decodeFleetEnvelope({ ...envelope, authors: {} }))).toBe(true);
    expect(
      Exit.isFailure(
        decodeFleetEnvelope({ ...envelope, frontier: { "fleet.nope": {} }, authors: {} }),
      ),
    ).toBe(true);
    const ops = (count: number) =>
      Array.from({ length: count }, (_, index) => ({ ...op, id: { author: "a", seq: index + 1 } }));
    expect(fleetPageWithinLimits(ops(FLEET_MAX_PAGE_OPS))).toBe(true);
    expect(fleetPageWithinLimits(ops(FLEET_MAX_PAGE_OPS + 1))).toBe(false);
    const big = { ...op, payload: "x".repeat(400 * 1024) };
    expect(fleetPageWithinLimits([big, big])).toBe(true);
    expect(fleetPageWithinLimits([big, big, big])).toBe(false);
  });
});

describe("fleet member statements", () => {
  const statement = (payload: FleetOperation["payload"]) =>
    ({ domain: "fleet.members", key: "statement", payload }) as const;

  it("gates a statement that names an icon, and reads a kind this version lacks", () => {
    const plain = { members: [], capabilities: ["members"] };
    expect(fleetOperationCapabilities(statement(plain))).toEqual(["members"]);
    const named = { ...plain, machine: "a-kind-from-a-newer-version" };
    expect(fleetOperationCapabilities(statement(named))).toEqual(["members", "members.machine"]);
    // A newer machine's statement still relays it; only its icon falls back.
    expect(fleetMembersStatementOf(statement(named))?.machine).toBe("a-kind-from-a-newer-version");
  });
});
