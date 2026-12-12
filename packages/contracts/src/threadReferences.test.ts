import { describe, expect, it } from "vite-plus/test";
import * as Exit from "effect/Exit";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import { ComposerContextRecord } from "./composerContext.ts";
import { decodeThreadReferenceEndpoint, decodeThreadReferenceGrant } from "./threadReferences.ts";

const REFERENCE = "a".repeat(64);
const SOURCE_MACHINE = "b".repeat(64);

const grant = {
  referenceId: REFERENCE,
  source: { environmentId: "env-source", machineId: SOURCE_MACHINE, threadId: "thread-source" },
  destination: {
    environmentId: "env-destination",
    machineId: "local:env-destination",
    threadId: "thread-destination",
  },
  controllerId: "local",
  controllerGeneration: "",
  expiresAtMs: 1_000,
};

const decodeRecord = Schema.decodeUnknownOption(ComposerContextRecord);

describe("thread reference grants", () => {
  it("decode a grant issued by another machine", () => {
    expect(Exit.isSuccess(decodeThreadReferenceGrant(grant))).toBe(true);
  });

  it("refuse a grant carrying a field this build does not know", () => {
    expect(Exit.isFailure(decodeThreadReferenceGrant({ ...grant, address: "10.0.0.1" }))).toBe(
      true,
    );
    expect(
      Exit.isFailure(
        decodeThreadReferenceGrant({ ...grant, source: { ...grant.source, binding: "x" } }),
      ),
    ).toBe(true);
  });

  it("refuse reference and machine ids that are not lowercase 64-character hex", () => {
    for (const referenceId of ["A".repeat(64), "a".repeat(63), `${"a".repeat(63)}g`]) {
      expect(Exit.isFailure(decodeThreadReferenceGrant({ ...grant, referenceId }))).toBe(true);
    }
    for (const machineId of ["B".repeat(64), "b".repeat(65), "local:", "local:has space"]) {
      expect(Exit.isFailure(decodeThreadReferenceEndpoint({ ...grant.source, machineId }))).toBe(
        true,
      );
    }
  });
});

describe("thread context records", () => {
  const thread = {
    version: 1,
    contextId: "ctx_1",
    kind: "thread",
    label: "Fix login flow",
    environmentId: "environment-1",
    threadId: "thread-1",
    title: "Fix login flow",
  };

  it("still decode when written before live references", () => {
    expect(Option.getOrThrow(decodeRecord(thread))).toEqual(thread);
  });

  it("carry the live reference granted for them", () => {
    expect(Option.getOrThrow(decodeRecord({ ...thread, referenceId: REFERENCE }))).toEqual({
      ...thread,
      referenceId: REFERENCE,
    });
  });
});
