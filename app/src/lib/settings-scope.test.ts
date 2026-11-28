import { describe, expect, test } from "bun:test";
import type { ModelCatalog, PreferenceEntry, PreferencesSnapshot, Settings } from "@melonsmasher/noli-contracts";
import { activeCatalog, commonModels, fleetChangeAllowed, materializePatch, patchChanges, preferenceSettings, saveFleet, settingValue } from "./settings-scope";

function settings(profile: string, retention: number): Settings & { storage_cleanup: NonNullable<Settings["storage_cleanup"]> } {
  return {
    revision: 1, chat_width: "comfortable", default_workspace: "worktree", submodule_policy: "skip", auto_respond_to_advisor: false,
    auto_settle_on_merge: true, auto_settle_on_close: true, auto_settle_after_days: null, refresh_interval_secs: 60,
    project_base_dir: `/projects/${profile}`,
    secret_store: { kind: "file", location: "fixture" },
    storage_cleanup: { worktree_on_delete: false, worktree_after_days: retention, worktree_on_merge: false, worktree_unchanged: false, browser_artifacts_after_days: null, logs_after_days: null },
    omp: { profiles: [{ id: profile, name: profile, source: { kind: "managed" }, config_files: [], enabled: true }], default_profile: profile, model_thinking: { "provider/model.1": "high", "provider/other": "low" } },
  };
}
const catalog: ModelCatalog = { fetched_ms: 1, refreshing: false, models: [{ id: "provider/model.1", name: "Model", provider: "provider", reasoning: true, thinking_levels: ["low", "high"] }], roles: [] };

describe("connected Noli settings fanout", () => {
  test("partial cleanup changes preserve each machine's paths, profiles and Noli effort preferences", () => {
    const changes = patchChanges({ storage_cleanup: { logs_after_days: 14 } });
    const first = settings("local", 7);
    const second = settings("remote", 30);
    const left = materializePatch(first, changes);
    const right = materializePatch(second, changes);
    expect(left.omp).toBeUndefined();
    expect(right.omp).toBeUndefined();
    expect(first.omp?.default_profile).toBe("local");
    expect(second.omp?.default_profile).toBe("remote");
    expect(second.omp?.model_thinking).toEqual(first.omp?.model_thinking);
    expect(left.storage_cleanup).toEqual({ browser_artifacts_after_days: null, logs_after_days: 14 });
    expect(right.storage_cleanup).toEqual(left.storage_cleanup);
    expect(first.storage_cleanup.worktree_after_days).toBe(7);
    expect(second.storage_cleanup.worktree_after_days).toBe(30);
    expect(right.storage_cleanup?.logs_after_days).toBe(14);
    expect(second.storage_cleanup?.logs_after_days).toBeNull();
  });
  test("local retention uses compiled opt-in defaults when cleanup is absent", () => {
    const current: Settings = { ...settings("missing", 7), storage_cleanup: undefined };
    const patch = materializePatch(current, patchChanges({ storage_cleanup: { logs_after_days: 14 } }));
    expect(patch.storage_cleanup).toEqual({ browser_artifacts_after_days: null, logs_after_days: 14 });
    expect(current.storage_cleanup).toBeUndefined();
    expect(patch.omp).toBeUndefined();
  });
  test("model map updates and deletion keep opaque dotted model ids and unrelated overrides", () => {
    const original = settings("default", 7);
    expect(settingValue(original, "omp.model_thinking.provider/model.1")).toBe("high");
    const patch = materializePatch(original, patchChanges({ omp: { model_thinking: { "provider/model.1": null, "provider/new.2": "high" } } }));
    expect(patch.omp?.model_thinking).toEqual({ "provider/other": "low", "provider/new.2": "high" });
    expect(original.omp?.model_thinking?.["provider/model.1"]).toBe("high");
  });
  test("nullable scalar changes retain wire clear/set semantics", () => {
    const original = settings("default", 7);
    expect(materializePatch(original, patchChanges({ project_base_dir: "clear" }))).toEqual({ project_base_dir: "clear" });
    expect(materializePatch(original, patchChanges({ project_base_dir: { set: "/new/projects" } }))).toEqual({ project_base_dir: { set: "/new/projects" } });
  });
  test("offline targets get no write and connected failures do not hide successful writes", async () => {
    const original = settings("default", 7);
    const targets = ["saved", "failed", "stale", "offline"].map(id => ({ id, label: id, connected: id !== "offline", settings: original, catalogs: { default: catalog } }));
    const writes: string[] = [];
    const results = await saveFleet(targets, patchChanges({ auto_respond_to_advisor: true }), async id => { writes.push(id); if (id === "failed") throw new Error("controlled failure"); return id === "stale" ? "stale" : "ok"; });
    expect(writes).toEqual(["saved", "failed", "stale"]);
    expect(results.map(result => result.status)).toEqual(["saved", "failed", "stale", "offline"]);
  });
  test("incompatible effort models are rejected on their target while compatible targets save", async () => {
    const original = settings("default", 7);
    const writes: string[] = [];
    const results = await saveFleet([{ id: "ok", label: "ok", connected: true, settings: original, catalogs: { default: catalog } }, { id: "missing", label: "missing", connected: true, settings: original, catalogs: {} }], patchChanges({ omp: { model_thinking: { "provider/model.1": "low" } } }), async id => { writes.push(id); return "ok"; });
    expect(writes).toEqual(["ok"]);
    expect(results.map(result => result.status)).toEqual(["saved", "incompatible"]);
  });
  test("fleet whitelist excludes credentials and machine-local paths", () => {
    const allowed = patchChanges({ auto_respond_to_advisor: true, omp: { model_thinking: { "provider/model.1": "high" } } });
    expect(allowed.every(fleetChangeAllowed)).toBe(true);
    const forbidden = patchChanges({ project_base_dir: { set: "/machine/folder" } });
    expect(forbidden.some(fleetChangeAllowed)).toBe(false);
    for (const path of ["omp.profiles", "omp.default_profile", "omp.binary", "omp.default_model", "omp.default_thinking", "omp.default_approval", "modelRoles", "tools.approvalMode"]) {
      expect(fleetChangeAllowed({ path, label: path, value: "changed" })).toBe(false);
    }
  });
  test("fleet catalogs resolve each machine’s active identity and intersect supported effort", () => {
    const first = settings("home", 7);
    const second = settings("work", 30);
    const remoteCatalog: ModelCatalog = { ...catalog, models: [{ ...catalog.models[0]!, thinking_levels: ["low"] }] };
    const catalogs = [activeCatalog(first, { home: catalog }), activeCatalog(second, { work: remoteCatalog })];
    expect(commonModels(catalogs).map(model => ({ id: model.id, effort: model.thinking_levels }))).toEqual([{ id: "provider/model.1", effort: ["low"] }]);
    expect(commonModels([catalogs[0], undefined])).toEqual([]);
    expect(catalog.models[0]!.thinking_levels).toEqual(["low", "high"]);
  });
  test("effort fanout uses active catalogs and preserves machine identities", async () => {
    const targets = ["home", "work"].map(id => ({ id, label: id, connected: true, settings: settings(id, 7), catalogs: { [id]: catalog } }));
    const writes: { id: string; profile: string | undefined }[] = [];
    const results = await saveFleet(targets, patchChanges({ omp: { model_thinking: { "provider/model.1": "low" } } }), async (id, patch) => { writes.push({ id, profile: patch.omp?.default_profile }); return "ok"; });
    expect(results.map(result => result.status)).toEqual(["saved", "saved"]);
    expect(writes).toEqual([{ id: "home", profile: "home" }, { id: "work", profile: "work" }]);
  });
  test("historical catalogs never make unavailable active effort compatible", async () => {
    const active = { ...catalog, models: [{ ...catalog.models[0]!, thinking_levels: ["low"] }] };
    const writes: string[] = [];
    const results = await saveFleet([{ id: "home", label: "home", connected: true, settings: settings("home", 7), catalogs: { home: active, archived: catalog } }], patchChanges({ omp: { model_thinking: { "provider/model.1": "high" } } }), async id => { writes.push(id); return "ok"; });
    expect(results[0]?.status).toBe("incompatible");
    expect(writes).toEqual([]);
  });
});

function preferences(entries: PreferenceEntry[]): PreferencesSnapshot {
  return { revision: "7", entries, pending: false, sync: { group_id: "fleet", peers: [], conflicts: [], pending_profiles: [], application_errors: {} } };
}
function refreshEntry(change: Partial<PreferenceEntry> = {}): PreferenceEntry {
  return {
    key: { field: "refresh_interval_secs" }, default_value: { field: "refresh_interval_secs", value: 60 },
    effective: { field: "refresh_interval_secs", value: 60 }, source: "this_machine", local: { mode: "default" },
    fleet: { mode: "set", value: { field: "refresh_interval_secs", value: 300 } }, candidates: [], conflict: false,
    ...change,
  };
}

describe("durable preference scopes", () => {
  test("fleet editing does not display this machine's explicit default", () => {
    const current = settings("home", 7);
    current.refresh_interval_secs = 900;
    const snapshot = preferences([refreshEntry()]);
    expect(preferenceSettings(current, snapshot, "fleet").refresh_interval_secs).toBe(300);
    expect(preferenceSettings(current, snapshot, "this_machine").refresh_interval_secs).toBe(60);
    const reset = preferences([refreshEntry({ fleet: { mode: "default" } })]);
    expect(preferenceSettings(current, reset, "fleet").refresh_interval_secs).toBe(60);
    expect(current.refresh_interval_secs).toBe(900);
  });
  test("inherit displays the fleet value while conflict falls back unless locally overridden", () => {
    const current = settings("home", 7);
    const inherited = preferences([refreshEntry({ local: null, source: "fleet", effective: { field: "refresh_interval_secs", value: 300 } })]);
    expect(preferenceSettings(current, inherited, "this_machine").refresh_interval_secs).toBe(300);
    const conflict = refreshEntry({ local: null, fleet: null, source: "conflict", conflict: true, candidates: [
      { author: "first", sequence: 1, desired: { mode: "set", value: { field: "refresh_interval_secs", value: 300 } } },
      { author: "second", sequence: 1, desired: { mode: "set", value: { field: "refresh_interval_secs", value: 900 } } },
    ] });
    expect(preferenceSettings(current, preferences([conflict]), "fleet").refresh_interval_secs).toBe(60);
    expect(preferenceSettings(current, preferences([conflict]), "this_machine").refresh_interval_secs).toBe(60);
    const local = { mode: "set", value: { field: "refresh_interval_secs", value: 900 } } as const;
    const overridden = preferences([{ ...conflict, local, source: "this_machine", effective: local.value }]);
    expect(preferenceSettings(current, overridden, "fleet").refresh_interval_secs).toBe(60);
    expect(preferenceSettings(current, overridden, "this_machine").refresh_interval_secs).toBe(900);
  });
  test("typed cleanup and task values preserve unrelated machine settings and the original view", () => {
    const current = settings("home", 7);
    const snapshot = preferences([
      { key: { field: "worktree_after_days" }, default_value: { field: "worktree_after_days", value: null }, effective: { field: "worktree_after_days", value: 30 }, source: "fleet", local: null, fleet: { mode: "set", value: { field: "worktree_after_days", value: 30 } }, candidates: [], conflict: false },
      { key: { field: "task_dismissal" }, default_value: { field: "task_dismissal", value: 120 }, effective: { field: "task_dismissal", value: 0 }, source: "fleet", local: null, fleet: { mode: "set", value: { field: "task_dismissal", value: 0 } }, candidates: [], conflict: false },
    ]);
    const projected = preferenceSettings(current, snapshot, "this_machine");
    expect(projected.storage_cleanup?.worktree_after_days).toBe(30);
    expect(projected.task_dismissal?.seconds).toBe(0);
    expect(projected.project_base_dir).toBe(current.project_base_dir);
    expect(projected.omp).toBe(current.omp);
    expect(current.storage_cleanup.worktree_after_days).toBe(7);
    expect(current.task_dismissal).toBeUndefined();
    expect(preferenceSettings(current, undefined, "this_machine")).toBe(current);
  });
  test("workspace, settlement and worktree controls display their chosen scope without changing local-only values", () => {
    const current = settings("home", 7);
    const entries: PreferenceEntry[] = [
      { key: { field: "default_workspace" }, default_value: { field: "default_workspace", value: "worktree" }, effective: { field: "default_workspace", value: "worktree" }, source: "this_machine", local: { mode: "default" }, fleet: { mode: "set", value: { field: "default_workspace", value: "checkout" } }, candidates: [], conflict: false },
      { key: { field: "submodule_policy" }, default_value: { field: "submodule_policy", value: "skip" }, effective: { field: "submodule_policy", value: "top_level" }, source: "this_machine", local: { mode: "set", value: { field: "submodule_policy", value: "top_level" } }, fleet: { mode: "set", value: { field: "submodule_policy", value: "recursive" } }, candidates: [], conflict: false },
      { key: { field: "auto_settle_on_merge" }, default_value: { field: "auto_settle_on_merge", value: true }, effective: { field: "auto_settle_on_merge", value: true }, source: "this_machine", local: { mode: "default" }, fleet: { mode: "set", value: { field: "auto_settle_on_merge", value: false } }, candidates: [], conflict: false },
      { key: { field: "auto_settle_on_close" }, default_value: { field: "auto_settle_on_close", value: true }, effective: { field: "auto_settle_on_close", value: false }, source: "fleet", local: null, fleet: { mode: "set", value: { field: "auto_settle_on_close", value: false } }, candidates: [], conflict: false },
      { key: { field: "auto_settle_after_days" }, default_value: { field: "auto_settle_after_days", value: null }, effective: { field: "auto_settle_after_days", value: null }, source: "this_machine", local: { mode: "default" }, fleet: { mode: "set", value: { field: "auto_settle_after_days", value: 14 } }, candidates: [], conflict: false },
      ...(["worktree_on_delete", "worktree_on_merge", "worktree_unchanged"] as const).map(field => ({ key: { field }, default_value: { field, value: false }, effective: { field, value: false }, source: "this_machine" as const, local: { mode: "default" as const }, fleet: { mode: "set" as const, value: { field, value: true } }, candidates: [], conflict: false })),
    ];
    const snapshot = preferences(entries);
    const fleet = preferenceSettings(current, snapshot, "fleet");
    const local = preferenceSettings(current, snapshot, "this_machine");
    expect([fleet.default_workspace, fleet.submodule_policy, fleet.auto_settle_on_merge, fleet.auto_settle_on_close, fleet.auto_settle_after_days]).toEqual(["checkout", "recursive", false, false, 14]);
    expect([local.default_workspace, local.submodule_policy, local.auto_settle_on_merge, local.auto_settle_on_close, local.auto_settle_after_days]).toEqual(["worktree", "top_level", true, false, null]);
    for (const field of ["worktree_on_delete", "worktree_on_merge", "worktree_unchanged"] as const) {
      expect(fleet.storage_cleanup?.[field]).toBe(true);
      expect(local.storage_cleanup?.[field]).toBe(false);
      expect(current.storage_cleanup[field]).toBe(false);
    }
    expect(fleet.storage_cleanup?.logs_after_days).toBe(current.storage_cleanup.logs_after_days);
    expect(fleet.project_base_dir).toBe(current.project_base_dir);
    expect(fleet.omp).toBe(current.omp);
  });
});
