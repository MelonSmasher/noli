import { describe, expect, test } from "bun:test";
import { checkGatewayInventory } from "./check-gateway-inventory";

const adopted = "| GW-INV-001 | Feature (`config:1-3`) | Adopted (#83, GW-83-SURFACES) |";
const excluded = "| GW-INV-002 | Other (`README:4`) | Excluded: no managed consumer |";
const gate = "| GW-83-SURFACES | #83 | GW-INV-001 | Route works |";
const valid = [adopted, excluded, gate].join("\n");

function expectFailure(source: string, message: string, references: Record<string, string> = {}) {
  expect(checkGatewayInventory(source, references).some(failure => failure.includes(message))).toBe(true);
}

describe("gateway inventory contract", () => {
  test("accepts adopted and excluded rows with cross-document references", () => {
    expect(checkGatewayInventory(valid, { "omp-surface.md": "Check GW-83-SURFACES" })).toEqual([]);
  });

  test("accepts letter-suffixed and named story owners", () => {
    for (const owner of ["#74a", "GW-SYNC", "GW-CREDSYNC", "GW-00"]) {
      expect(checkGatewayInventory(valid.replace("Adopted (#83", `Adopted (${owner}`))).toEqual([]);
    }
  });

  test("rejects missing, duplicate and out-of-order inventory IDs", () => {
    expectFailure("", "no inventory rows");
    expectFailure([adopted, adopted, gate].join("\n"), "duplicate inventory ID");
    expectFailure(valid.replace("GW-INV-002", "GW-INV-003"), "expected sequential ID");
    expectFailure([excluded, adopted, gate].join("\n"), "expected sequential ID");
  });

  test("rejects malformed rows rather than silently skipping them", () => {
    expectFailure(valid.replace("GW-INV-001 | Feature", "GW-INV-1 | Feature"), "malformed inventory row");
    expectFailure(valid.replace("Feature (`config:1-3`)", "Feature | extra (`config:1-3`)"), "malformed inventory row");
    expectFailure(valid.replace("Route works |", "Route works | extra |"), "malformed gate row");
  });

  test("accepts escaped table pipes", () => {
    expect(checkGatewayInventory(valid.replace("Feature", "Feature a\\|b"))).toEqual([]);
  });

  test("requires adoption owner and gate within the adoption declaration", () => {
    expectFailure(valid.replace("#83, GW-83-SURFACES", "GW-83-SURFACES"), "requires an owner story");
    expectFailure(valid.replace("Adopted (#83, GW-83-SURFACES)", "Adopted (#83) see GW-83-SURFACES"), "requires a defined gate");
    expectFailure(valid.replace("Adopted (#83, GW-83-SURFACES)", "Adopted GW-83-SURFACES"), "requires an owner story");
  });

  test("rejects unknown gates even beside a valid gate", () => {
    expectFailure(valid.replace("Adopted (#83, GW-83-SURFACES)", "Adopted (#83, GW-83-SURFACES/GW-83-MISSING)"), "undefined gate GW-83-MISSING");
    expectFailure(valid, "undefined gate GW-86-COMPACT", { "omp-surface.md": "GW-86-COMPACT" });
  });

  test("rejects duplicate and absent gate definitions", () => {
    expectFailure(`${valid}\n${gate}`, "duplicate gate");
    expectFailure(adopted, "no gate definitions");
  });

  test("requires source evidence and explicit disposition", () => {
    expectFailure(valid.replace("`config:1-3`", "config"), "missing source line reference");
    expectFailure(valid.replace("Excluded: no managed consumer", "Later"), "expected Adopted");
  });

  test("requires matrix gate coverage and rejects dangling inventory IDs", () => {
    expectFailure(valid.replace("| GW-INV-001 | Route works", "| none | Route works"), "gate requires inventory coverage");
    expectFailure(valid.replace("| GW-INV-001 | Route works", "| GW-INV-999 | Route works"), "undefined inventory row GW-INV-999");
    expectFailure(valid.replace("| GW-INV-001 | Route works", "| GW-INV-001,999 | Route works"), "undefined inventory row GW-INV-999");
  });

  test("requires each adopted row to be covered by one of its declared gates", () => {
    expectFailure(valid.replace("| GW-INV-001 | Route works", "| GW-INV-002 | Route works"), "Adopted row is not covered");
  });

  test("resolves full and abbreviated inventory ranges and lists", () => {
    for (const coverage of ["GW-INV-001–002", "GW-INV-001-GW-INV-002", "GW-INV-001,002", "GW-INV-001/002"]) {
      expect(checkGatewayInventory(valid.replace("| GW-INV-001 | Route works", `| ${coverage} | Route works`))).toEqual([]);
    }
    expectFailure(valid.replace("| GW-INV-001 | Route works", "| GW-INV-001–003 | Route works"), "undefined inventory row GW-INV-003");
    expectFailure(valid.replace("| GW-INV-001 | Route works", "| GW-INV-002–001 | Route works"), "reversed inventory range");
  });
});
