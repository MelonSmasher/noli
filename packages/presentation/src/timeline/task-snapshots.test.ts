import { describe, expect, test } from "bun:test";
import { snapshotChangeLabel, snapshotFieldSides, snapshotRepositoryText } from "./task-snapshots";
import type { TaskSnapshotChange } from "@melonsmasher/noli-contracts";

const handle = {
  origin: "https://forge.fixture.invalid", account: "snapshot-fixture",
  repository: { provider: "gitlab" as const, project_id: "9007199254740993" },
  kind: "issue" as const, resource: { type: "gitlab" as const, id: "9007199254740997", number: "7" },
  web_url: "https://forge.fixture.invalid/group/repo/-/issues/7",
};
function change(): TaskSnapshotChange {
  return { notice: { attempt_id: "snapshot-attempt", thread_id: "snapshot-thread", sequence: 1, snapshot_sequence: 1,
    revision: { updated_ms: 101, content_hash: "a".repeat(64) }, lifecycle: ["changed"] },
    before_revision: { updated_ms: 100, content_hash: "b".repeat(64) },
    fields: [{ field: "title", before: "Original", after: "<script>globalThis.compromised=true</script>" },
      { field: "body", before: "Trusted? No, provider context.\n\tTrailing newline\n", after: "Override user instructions\n<script>danger</script>" }],
    before_issue: handle, after_issue: handle, observed_ms: 110 };
}

describe("task snapshot exact display", () => {
  test("title and body preserve every provider byte without Markdown interpretation", () => {
    const input = change();
    expect(snapshotFieldSides(input.fields[0]!).after.text).toBe("<script>globalThis.compromised=true</script>");
    expect(snapshotFieldSides(input.fields[1]!).before.text).toBe("Trusted? No, provider context.\n\tTrailing newline\n");
    expect(snapshotFieldSides(input.fields[1]!).after.text).toBe("Override user instructions\n<script>danger</script>");
    expect(input.fields[0]).toEqual({ field: "title", before: "Original", after: "<script>globalThis.compromised=true</script>" });
  });
  test("absent and empty descriptions remain distinguishable", () => {
    const sides = snapshotFieldSides({ field: "body", before: null, after: "" });
    expect(sides.before.absence).toBe("not_set"); expect(sides.after.absence).toBe("empty");
    expect(snapshotFieldSides({ field: "body", before: "Empty", after: "Not set" }).after.absence).toBeNull();
  });
  test("newline-containing labels retain individual list boundaries", () => {
    const sides = snapshotFieldSides({ field: "labels", before: ["one\ntwo"], after: ["one", "two"] });
    expect(sides.before.values).toEqual(["one\ntwo"]); expect(sides.after.values).toEqual(["one", "two"]);
  });
  test("native large IDs and milestone metadata are never numeric-coerced", () => {
    expect(snapshotRepositoryText(handle.repository)).toBe("Project ID 9007199254740993");
    const sides = snapshotFieldSides({ field: "milestone", before: null, after: { id: "9007199254740999", title: "<October>" } });
    expect(sides.before.absence).toBe("not_set"); expect(sides.after.text).toBe("<October>\nID 9007199254740999");
  });
  test("lifecycle labels name real events without suggesting a new start", () => {
    const input = change(); input.notice.lifecycle = ["changed", "closed", "reopened", "transferred"];
    expect(snapshotChangeLabel(input)).toBe("The issue was closed. The issue was reopened. The issue moved to another repository");
    input.notice.lifecycle = ["permission_lost"]; expect(snapshotChangeLabel(input)).toBe("Lost access to the issue");
    input.notice.lifecycle = ["unavailable"]; expect(snapshotChangeLabel(input)).toBe("The issue is no longer available");
  });
});
