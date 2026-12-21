import { assert, it } from "@effect/vitest";
import type { FleetDomain } from "@noli/contracts";

import * as FleetJournal from "./FleetJournal.ts";
import { fleetRelayClosure } from "./FleetMembers.ts";
import { fleetPrivateKeyFromSeed, fleetPublicKeyBytes } from "./fleetSignature.ts";

const machine = (index: number) => {
  const seed = new Uint8Array(32).fill(7);
  new DataView(seed.buffer).setUint32(0, index);
  const bytes = fleetPublicKeyBytes(fleetPrivateKeyFromSeed(seed));
  return FleetJournal.fleetMember(`transport-${index}`, bytes)!;
};
const [SELF, A, B, C, D] = [1, 2, 3, 4, 5].map(machine) as [
  FleetJournal.FleetMember,
  FleetJournal.FleetMember,
  FleetJournal.FleetMember,
  FleetJournal.FleetMember,
  FleetJournal.FleetMember,
];
const ALL: ReadonlyArray<FleetDomain> = [
  "fleet.policy",
  "fleet.accounts",
  "fleet.secrets",
  "fleet.usage",
];

const vouch = (member: FleetJournal.FleetMember, domains = ALL) => ({
  author: member.author,
  publicKey: member.publicKey,
  name: member.transport,
  domains,
});

const closure = (input: {
  readonly members: ReadonlyArray<FleetJournal.FleetMember>;
  readonly statements: ReadonlyArray<
    readonly [FleetJournal.FleetMember, ReadonlyArray<ReturnType<typeof vouch>>]
  >;
  readonly granted?: ReadonlyArray<FleetDomain>;
  readonly pinned?: ReadonlyArray<FleetJournal.FleetMember>;
}) =>
  fleetRelayClosure({
    self: SELF.author,
    members: new Map(input.members.map((member) => [member.transport, member])),
    granted: (_transport, domain) => (input.granted ?? ALL).includes(domain),
    pinned: new Set([SELF, ...(input.pinned ?? [])].map((member) => member.author)),
    statements: new Map(input.statements.map(([author, list]) => [author.author, list])),
    capabilities: new Map(),
    machines: new Map(),
  });

const domainsOf = (
  relayed: ReturnType<typeof closure>,
  member: FleetJournal.FleetMember,
): ReadonlyArray<FleetDomain> => [...(relayed.get(member.author)?.domains ?? [])].sort();

it("relays machines down a chain of statements, through the paired machine it starts at", () => {
  // This machine pairs with A; A pairs with B; B pairs with C.
  const relayed = closure({
    members: [A],
    statements: [
      [A, [vouch(SELF), vouch(B)]],
      [B, [vouch(A), vouch(C)]],
    ],
  });
  assert.deepStrictEqual([...relayed.keys()].sort(), [B.author, C.author].sort());
  assert.strictEqual(relayed.get(C.author)?.via, A.transport);
  assert.deepStrictEqual(domainsOf(relayed, C), [...ALL].sort());
  // C's statement has not arrived, so what it reaches is not known yet.
  assert.isFalse(relayed.has(D.author));
});

it("relays a domain only where every hop on the chain shares it", () => {
  const relayed = closure({
    members: [A],
    granted: ["fleet.policy", "fleet.accounts"],
    statements: [
      [A, [vouch(B, ["fleet.accounts", "fleet.secrets"])]],
      [B, [vouch(C, ["fleet.policy", "fleet.accounts"])]],
    ],
  });
  assert.deepStrictEqual(domainsOf(relayed, B), ["fleet.accounts"]);
  assert.deepStrictEqual(domainsOf(relayed, C), ["fleet.accounts"]);
});

it("never relays a machine this one pinned, and drops one no statement still names", () => {
  // B was paired here once and unpaired, or holds back a key change: only this machine decides.
  const pinned = closure({
    members: [A],
    pinned: [B],
    statements: [
      [A, [vouch(B)]],
      [B, [vouch(C)]],
    ],
  });
  assert.isFalse(pinned.has(B.author));
  assert.isFalse(pinned.has(C.author));

  // A unpaired B: its new statement leaves B out, and B's own statement no longer counts.
  const dropped = closure({
    members: [A],
    statements: [
      [A, []],
      [B, [vouch(C)]],
    ],
  });
  assert.strictEqual(dropped.size, 0);
});

it("never lets a chain give back a domain this machine withholds from a paired machine", () => {
  // A is paired here without accounts; D's statement shares accounts with A.
  const relayed = fleetRelayClosure({
    self: SELF.author,
    members: new Map([
      [A.transport, A],
      [D.transport, D],
    ]),
    granted: (transport, domain) => transport === D.transport || domain === "fleet.policy",
    pinned: new Set([SELF.author]),
    statements: new Map([[D.author, [vouch(A)]]]),
    capabilities: new Map(),
    machines: new Map(),
  });
  assert.strictEqual(relayed.size, 0);
});

it("accepts a relayed machine beyond its statements only once its own statement arrives", () => {
  const relayed = closure({ members: [A], statements: [[A, [vouch(B)]]] }).get(B.author)!;
  // B predates relaying or its statement is on its way: only its statement may come in.
  assert.isTrue(FleetJournal.relayedIn(relayed, "fleet.members"));
  assert.isFalse(FleetJournal.relayedIn(relayed, "fleet.secrets"));
  assert.isTrue(
    FleetJournal.relayedIn({ ...relayed, capabilities: new Set(["members"]) }, "fleet.secrets"),
  );
});

it("relays no more machines than a page can offer", () => {
  const many = Array.from({ length: 1100 }, (_, index) => machine(1000 + index));
  const relayed = closure({ members: [A, D], statements: [[A, many.map((m) => vouch(m))]] });
  // This machine and its two members fill the rest of the 1024 authors a page may offer.
  assert.strictEqual(relayed.size, 1021);
});

it("keeps a machine another chain still reaches, and statements that loop back add nothing", () => {
  const relayed = closure({
    members: [A, D],
    statements: [
      [A, [vouch(SELF), vouch(D)]],
      [D, [vouch(A), vouch(C)]],
      [C, [vouch(D), vouch(SELF)]],
    ],
  });
  // D is paired here, so only C is relayed, through D.
  assert.deepStrictEqual([...relayed.keys()], [C.author]);
  assert.strictEqual(relayed.get(C.author)?.via, D.transport);
});
