import { expect, test } from "bun:test";
import type { ModelView, RoutingPolicyDto } from "@melonsmasher/noli-contracts";
import { accountField, commonEfforts, EFFORT_LEVELS, effortAvailability, familySelector, favoriteField, matchesScope, modelBlocked, modelField, pickerIds, ScopedRequests, scopeKey, setEffortEnabled, sourceSelector, updateModelRule } from "./policy-form";

test("whole selector paths escape slashes and tildes exactly once", () => {
  expect(modelField(sourceSelector("a~b", "vendor/model"))).toBe("models/account:a~0b~1vendor~1model");
  expect(modelField(familySelector("openai-compatible", "vendor/model"))).toBe("models/openai-compatible~1vendor~1model");
  expect(favoriteField("vendor/model~preview")).toBe("favorite_models/vendor~1model~0preview");
  expect(favoriteField("vendor/~1model")).toBe("favorite_models/vendor~1~01model");
  expect(accountField("a/b~c", "enabled")).toBe("accounts/a~1b~0c/enabled");
});

test("availability edits retain metadata, payload rules and future fields without mutation", () => {
  const rule = { ...updateModelRule(undefined, {}), hidden: true, alias: "short", display_name: "Work", capabilities: { context_window: 128000, max_output_tokens: 4096 }, payload_defaults: { temperature: 0.3 }, payload_overrides: { stream: true }, payload_filters: ["trace"], effort_map: { high: "deep" }, disabled_efforts: ["high"], native_tools: { x_search: true }, max_concurrent: 3, future: "preserved" };
  const next = updateModelRule(rule, { hidden: false });
  expect(next).toEqual({ ...rule, hidden: false });
  expect(rule.hidden).toBe(true);
  expect(updateModelRule(undefined, { hidden: true }).payload_filters).toEqual([]);
  expect(updateModelRule(undefined, { hidden: true }).disabled_efforts).toEqual([]);
});

test("broader disables dominate exact account allows and selectors remain case sensitive", () => {
  const policy = { models: { "vendor/*": updateModelRule(undefined, { hidden: true }), "openai/model": updateModelRule(undefined, { hidden: true }), "account:a/model": updateModelRule(undefined, { hidden: false }) } } as unknown as RoutingPolicyDto;
  expect(modelBlocked(policy, "model", "openai", "a")).toBe(true);
  expect(modelBlocked(policy, "model", "gemini", "a")).toBe(false);
  expect(modelBlocked(policy, "vendor/name")).toBe(true);
  expect(modelBlocked(policy, "Vendor/name")).toBe(false);
  expect(modelBlocked({ ...policy, models: { "a*b*c": updateModelRule(undefined, { hidden: true }) } }, "axbyc")).toBe(true);
  expect(modelBlocked({ ...policy, models: { "a*b*c": updateModelRule(undefined, { hidden: true }) } }, "axbycx")).toBe(false);
});

test("role effort requires the entire chain, including unknown fallback metadata", () => {
  const models = [{ id: "a", reasoning_levels: ["low", "high"] }, { id: "b", reasoning_levels: ["high", "max"] }] as ModelView[];
  expect(commonEfforts({ primary: "a", effort: null, fallbacks: ["b"] }, models)).toEqual(["high"]);
  expect(commonEfforts({ primary: "a", effort: null, fallbacks: ["unknown"] }, models)).toEqual([]);
  expect(commonEfforts({ primary: "a", effort: null, fallbacks: [] }, models)).toEqual(["low", "high"]);
});

test("role effort choices use allowed catalog levels without restoring an empty filtered list", () => {
  const models = [{ id: "a", reasoning_levels: ["low", "high"], allowed_reasoning_levels: ["low"] }, { id: "b", reasoning_levels: ["low", "high"], allowed_reasoning_levels: [] }] as ModelView[];
  expect(commonEfforts({ primary: "a", effort: null, fallbacks: [] }, models)).toEqual(["low"]);
  expect(commonEfforts({ primary: "a", effort: null, fallbacks: ["b"] }, models)).toEqual([]);
});

test("effort controls retain supported disabled levels and union global provider and model restrictions", () => {
  const policy = { models: {
    "*": updateModelRule(undefined, { disabled_efforts: ["low"] }),
    "openai/*": updateModelRule(undefined, { disabled_efforts: ["high"] }),
    "vendor/model": updateModelRule(undefined, { disabled_efforts: ["medium"] }),
    "openai/vendor/model": updateModelRule(undefined, { disabled_efforts: ["max"] }),
    "anthropic/*": updateModelRule(undefined, { disabled_efforts: ["minimal"] }),
  } } as unknown as RoutingPolicyDto;
  expect(effortAvailability(policy, "openai/vendor/model", ["auto", "low", "medium", "high", "max"], ["vendor/model"])).toEqual([
    { level: "low", disabled: true, blockedBy: ["*"] },
    { level: "medium", disabled: true, blockedBy: ["vendor/model"] },
    { level: "high", disabled: true, blockedBy: ["openai/*"] },
    { level: "max", disabled: true, blockedBy: [] },
  ]);
  expect(effortAvailability(policy, "openai/*").find(state => state.level === "high")).toEqual({ level: "high", disabled: true, blockedBy: [] });
  expect(effortAvailability(policy, "openai/*").find(state => state.level === "low")?.blockedBy).toEqual(["*"]);
  expect(effortAvailability(policy, "*").map(state => state.level)).toEqual([...EFFORT_LEVELS]);
});

test("reenabling model effort preserves hidden state metadata and all broader restrictions", () => {
  const rule = updateModelRule(undefined, { hidden: true, alias: "work", effort_map: { high: "deep" }, payload_defaults: { temperature: 0.4 }, disabled_efforts: ["high", "max"] });
  const next = setEffortEnabled(rule, "high", true);
  expect(next).toEqual({ ...rule, disabled_efforts: ["max"] });
  expect(rule.disabled_efforts).toEqual(["high", "max"]);
  expect(setEffortEnabled(next, "low", false).disabled_efforts).toEqual(["low", "max"]);
  const policy = { models: { "*": updateModelRule(undefined, { disabled_efforts: ["high"] }), "openai/model": next } } as unknown as RoutingPolicyDto;
  expect(effortAvailability(policy, "openai/model", ["high"])).toEqual([{ level: "high", disabled: true, blockedBy: ["*"] }]);
});

test("Auto is never a togglable or persisted disabled effort", () => {
  const rule = updateModelRule(undefined, { disabled_efforts: ["high"] });
  expect(setEffortEnabled(rule, "auto", false)).toEqual(rule);
  expect(setEffortEnabled(rule, "unknown", false)).toEqual(rule);
  expect(setEffortEnabled(undefined, "auto", false).disabled_efforts).toEqual([]);
  expect(effortAvailability({ models: {} } as RoutingPolicyDto, "openai/model", ["auto"])).toEqual([]);
});

test("machine whole-rule override clears its inherited local effort restriction but not a global restriction", () => {
  const fleet = { models: {
    "*": updateModelRule(undefined, { disabled_efforts: ["low"] }),
    "openai/*": updateModelRule(undefined, { disabled_efforts: ["high"] }),
  } } as unknown as RoutingPolicyDto;
  const local = { ...fleet, models: { ...fleet.models, "openai/*": updateModelRule(fleet.models["openai/*"], { disabled_efforts: [] }) } };
  expect(effortAvailability(fleet, "openai/*", ["low", "high"]).map(state => state.disabled)).toEqual([true, true]);
  expect(effortAvailability(local, "openai/*", ["low", "high"]).map(state => state.disabled)).toEqual([true, false]);
  expect(effortAvailability(local, "openai/model", ["low", "high"]).map(state => state.disabled)).toEqual([true, false]);
});

test("request generations reject earlier machine/scope and ABA scope transitions", () => {
  const guard = new ScopedRequests();
  const fleet = scopeKey("one", { scope: "fleet" }), local = scopeKey("one", { scope: "this_machine" });
  const first = guard.begin(fleet);
  guard.begin(local);
  const returned = guard.begin(fleet);
  expect(guard.accepts(fleet, first)).toBe(false);
  expect(guard.accepts(fleet, returned)).toBe(true);
  expect(guard.accepts(scopeKey("two", { scope: "fleet" }), returned)).toBe(false);
  expect(matchesScope({ scope: "machine", machine_id: "gateway-id" }, { scope: "this_machine" })).toBe(true);
  expect(matchesScope({ scope: "this_machine" }, { scope: "fleet" })).toBe(false);
  expect(matchesScope({ scope: "machine", machine_id: "a" }, { scope: "machine", machine_id: "b" })).toBe(false);
});

test("device picker identities preserve internal model slashes and deduplicate saved aliases", () => {
  expect(pickerIds("vendor/model", [{ id: "noli-openai-chat/vendor/model" }, { id: "noli-openai-chat/vendor/model" }, { id: "vendor/model" }, { id: "other/model" }])).toEqual(["noli-openai-chat/vendor/model"]);
  expect(pickerIds("disabled", [])).toEqual(["disabled"]);
});
