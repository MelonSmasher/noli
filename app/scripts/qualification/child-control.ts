#!/usr/bin/env bun
// Same Chromium workload with one scratch-only regression restored. A failed
// targeted budget is required; crashes or missing producers never pass.
import assert from "node:assert/strict";
import { join } from "node:path";

const args = process.argv.slice(2);
const persistence = args.includes("--persistence");
const lifecycle = args.includes("--lifecycle");
assert(!(persistence && lifecycle), "choose one regression control");
const index = args.indexOf("--out");
assert(index >= 0 && args[index + 1], "--out REPORT.json is required");
const out = args[index + 1]!;
const control = lifecycle ? "--child-persist-every-transition" : persistence ? "--child-persist-every-event" : "--child-full-reread";
const child = Bun.spawn([process.execPath, join(import.meta.dir, "qualify.ts"), ...args.filter(arg => arg !== "--persistence" && arg !== "--lifecycle"), "--scenarios", "subagent-churn", "--runs", "1", control], { stdout: "inherit", stderr: "inherit" });
assert.equal(await child.exited, 1, "regression control must fail qualification, not crash or pass");
const report: unknown = await Bun.file(out).json();
assert(report && typeof report === "object" && "scenarios" in report && Array.isArray(report.scenarios), "missing scenarios");
const scenario = report.scenarios.find((value: unknown) => value && typeof value === "object" && "name" in value && value.name === "subagent-churn");
assert(scenario && typeof scenario === "object" && "checks" in scenario && Array.isArray(scenario.checks), "missing churn checks");
const target = lifecycle ? "lifecycle child metadata saves" : persistence ? "selected child burst history saves" : "selected child agents.output bytes per changed span";
const measured = scenario.checks.find((value: unknown) => value && typeof value === "object" && "name" in value && value.name === target);
assert(measured && typeof measured === "object" && "value" in measured && typeof measured.value === "number" && "budget" in measured && typeof measured.budget === "number" && "pass" in measured, "missing measured control check");
assert.equal(measured.pass, false, "control must fail its targeted budget specifically");
assert(measured.value > measured.budget, "control measurement must exceed its budget");
for (const name of ["child producer and roster samples complete", "selected child incremental reads observed", "hidden child agents.output calls", "selected child interaction integrity", "persistence burst exceeds quiet-window write allowance", "burst child producer and roster samples complete", "persistence burst interaction integrity", "lifecycle producer samples complete", "lifecycle history projections observed", "lifecycle hidden child output calls", "lifecycle interaction integrity"]) {
  const checks = scenario.checks.filter((value: unknown) => value && typeof value === "object" && "name" in value && value.name === name);
  assert(checks.length > 0 && checks.every((value: unknown) => value && typeof value === "object" && "pass" in value && value.pass === true), `control failed an unrelated prerequisite: ${name}`);
}
console.log(`${lifecycle ? "PER_TRANSITION_PERSISTENCE" : persistence ? "PER_EVENT_PERSISTENCE" : "FULL_REREAD"}_CONTROL_REJECTED: ${measured.value} > ${measured.budget}; report ${out}`);
