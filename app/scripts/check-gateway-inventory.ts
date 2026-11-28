// Validate the gateway inventory contract independently of its implementation gates.
import { resolve } from "node:path";

const gatePattern = /\bGW-(?!INV-)[A-Z0-9]+(?:-[A-Z0-9]+)+\b/g;
const ownerPattern = /(?:#\d+[a-z]?\b|\bGW-(?:00|SYNC|CREDSYNC)\b)/;

function inventoryCoverage(source: string, location: string, rows: ReadonlySet<string>, failures: string[]): Set<string> {
  const covered = new Set<string>();
  // A prefix starts a list; subsequent comma/slash entries may omit it.
  const lists = source.matchAll(/\bGW-INV-\d{3}(?:\s*[-–]\s*(?:GW-INV-)?\d{3})?(?:\s*[,/]\s*(?:GW-INV-)?\d{3}(?:\s*[-–]\s*(?:GW-INV-)?\d{3})?)*/g);
  for (const [list] of lists) {
    for (const entry of list.split(/[,/]/)) {
      const range = entry.replaceAll("GW-INV-", "").trim().split(/\s*[-–]\s*/).map(Number);
      const start = range[0]!;
      const end = range[1] ?? start;
      if (end < start) failures.push(`${location}: reversed inventory range ${entry.trim()}`);
      for (let number = start; number <= end; number++) {
        const id = `GW-INV-${String(number).padStart(3, "0")}`;
        if (!rows.has(id)) failures.push(`${location}: undefined inventory row ${id}`);
        else covered.add(id);
      }
    }
  }
  return covered;
}

export function checkGatewayInventory(
  inventory: string,
  references: Readonly<Record<string, string>> = {},
): string[] {
  const failures: string[] = [];
  const rows: { id: string; capability: string; disposition: string; line: number }[] = [];
  const gates = new Set<string>();
  const gateRows: { id: string; coverage: string; line: number }[] = [];
  for (const [index, line] of inventory.split(/\r?\n/).entries()) {
    if (!line.trimStart().startsWith("|")) continue;
    const cells = line.split(/(?<!\\)\|/).slice(1, -1).map(cell => cell.trim());
    const id = cells[0] ?? "";
    if (id.startsWith("GW-INV-")) {
      if (!/^GW-INV-\d{3}$/.test(id) || cells.length !== 3) {
        failures.push(`inventory.md:${index + 1}: malformed inventory row ${id}`);
        continue;
      }
      rows.push({ id, capability: cells[1]!, disposition: cells[2]!, line: index + 1 });
    } else if (/^GW-[A-Z0-9]+(?:-[A-Z0-9]+)+$/.test(id)) {
      if (cells.length !== 4) failures.push(`inventory.md:${index + 1}: malformed gate row ${id}`);
      if (gates.has(id)) failures.push(`inventory.md:${index + 1}: duplicate gate ${id}`);
      gates.add(id);
      gateRows.push({ id, coverage: cells[2] ?? "", line: index + 1 });
    }
  }
  if (!rows.length) failures.push("inventory.md: no inventory rows");
  if (!gates.size) failures.push("inventory.md: no gate definitions");
  const seen = new Set<string>();
  for (const [index, row] of rows.entries()) {
    const location = `inventory.md:${row.line}: ${row.id}`;
    if (seen.has(row.id)) failures.push(`${location}: duplicate inventory ID`);
    seen.add(row.id);
    const expected = `GW-INV-${String(index + 1).padStart(3, "0")}`;
    if (row.id !== expected) failures.push(`${location}: expected sequential ID ${expected}`);
    if (!/`[^`]+:\d/.test(row.capability)) failures.push(`${location}: missing source line reference`);
    if (row.disposition.startsWith("Adopted")) {
      const adoption = /^Adopted\s*\(([^)]*)\)/.exec(row.disposition)?.[1];
      if (!adoption || !ownerPattern.test(adoption)) failures.push(`${location}: Adopted requires an owner story`);
      const gateRefs = adoption?.match(gatePattern) ?? [];
      if (!gateRefs.some(gate => gates.has(gate))) failures.push(`${location}: Adopted requires a defined gate`);
    } else if (!/^Excluded\b.+/.test(row.disposition)) {
      failures.push(`${location}: expected Adopted(owner, gates) or Excluded with rationale`);
    }
  }
  const coverageByGate = new Map<string, Set<string>>();
  for (const gate of gateRows) {
    const location = `inventory.md:${gate.line}: ${gate.id}`;
    const coverage = inventoryCoverage(gate.coverage, location, seen, failures);
    if (!coverage.size) failures.push(`${location}: gate requires inventory coverage`);
    coverageByGate.set(gate.id, coverage);
  }
  for (const row of rows) {
    if (!row.disposition.startsWith("Adopted")) continue;
    const adoption = /^Adopted\s*\(([^)]*)\)/.exec(row.disposition)?.[1] ?? "";
    if (!(adoption.match(gatePattern) ?? []).some(gate => coverageByGate.get(gate)?.has(row.id))) {
      failures.push(`inventory.md:${row.line}: ${row.id}: Adopted row is not covered by any of its gates`);
    }
  }
  for (const [name, source] of Object.entries({ "inventory.md": inventory, ...references })) {
    for (const [index, line] of source.split(/\r?\n/).entries()) {
      for (const gate of new Set(line.match(gatePattern) ?? [])) {
        if (!gates.has(gate)) failures.push(`${name}:${index + 1}: undefined gate ${gate}`);
      }
    }
  }
  return failures;
}

if (import.meta.main) {
  const root = resolve(import.meta.dir, "../..");
  const inventory = await Bun.file(resolve(root, "docs/gateway/inventory.md")).text();
  const references = {
    "omp-surface.md": await Bun.file(resolve(root, "docs/gateway/omp-surface.md")).text(),
  };
  const failures = checkGatewayInventory(inventory, references);
  if (failures.length) {
    console.error(failures.join("\n"));
    process.exit(1);
  }
  console.log("Gateway inventory conventions passed");
}
