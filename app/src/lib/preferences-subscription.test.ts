import { expect, test } from "bun:test";

// Use a separate process because other store suites replace ./api process-wide.
// This suite keeps the production API, router, rune store and scope consumer.
test("preference subscriptions fence failed acquisitions, expose stale values and release ownership", async () => {
  const source = `
    import assert from "node:assert/strict";
    import { mockIPC } from "@tauri-apps/api/mocks";
    import { effect_root, user_effect, flush } from "svelte/internal/client";
    const timers = new Map();
    let nextTimer = 0;
    globalThis.window = {
      crypto: globalThis.crypto,
      clearTimeout(id) { timers.delete(id); },
      setTimeout(callback) { timers.set(++nextTimer, callback); return nextTimer; },
    };
    const opens = [], closes = [], writes = [];
    let next = 1, fail = true, gate = null, readGate = null, applyGate = null;
    const snapshot = revision => ({ revision, entries: [], sync: { group_id: "fleet", peers: [] } });
    mockIPC(async (command, args) => {
      if (command === "client_open") {
        const id = next++;
        opens.push({ id, stream: args.stream.stream });
        if (args.stream.stream === "preferences") {
          if (fail) throw new Error("initial open failed");
          if (gate) await gate.promise;
        }
        return id;
      }
      if (command === "client_close") { closes.push(args.streamId); return null; }
      if (command === "client_call") {
        writes.push(args.call.command);
        const reply = args.call.command.command === "preferences.get" ? readGate : applyGate;
        return { command: args.call.command.command, result: reply ? await reply.promise : snapshot("99") };
      }
      throw new Error("Unexpected IPC " + command);
    });
    // Load the real singleton only after its desktop IPC boundary is installed.
    const { store } = await import("./src/lib/store.svelte.ts");
    const { SettingsScope } = await import("./src/lib/settings-scope.svelte.ts");
    const { streamRouter } = await import("./src/lib/stream-router.ts");
    const { toasts } = await import("./src/lib/toasts.svelte.ts");
    store.machines = [{ machine: { id: "local", label: "Local", transport: { kind: "local" } }, state: { state: "connected" } }];
    store.settings.local = { revision: 1 };
    store.view = "settings";
    store.settingsSection = "tasks";
    const scope = new SettingsScope("test", "local");
    const settle = async () => { for (let i = 0; i < 12; i++) { await Promise.resolve(); flush(); } };
    const preferences = () => opens.filter(open => open.stream === "preferences");
    const latest = () => preferences().at(-1).id;
    const deliver = (id, event) => streamRouter.route({ machine_id: "local", stream_id: id, event });
    const value = (id, revision) => deliver(id, { kind: "items", items: [{ stream: "preferences", item: snapshot(revision) }] });
    const end = (id, reason) => deliver(id, { kind: "ended", end: reason === "failed" ? { reason, error: { message: "lost stream", class: "unavailable", code: "lost" } } : { reason } });
    const mounted = effect_root(() => user_effect(() => scope.watch()));
    await settle();
    assert.equal(scope.preferencesStatus.state, "failed");
    assert.equal(scope.preferencesReady, false);
    assert.equal(preferences().length, 1, "failure must not retrigger the mounted scope effect");
    fail = false;
    store.retryPreferences("local");
    await settle();
    const first = latest();
    assert.equal(scope.preferencesStatus.state, "loading");
    value(first, "2");
    await settle();
    assert.equal(scope.preferencesReady, true);
    const shared = store.watchPreferences("local");
    assert.equal(preferences().length, 2);
    end(first, "failed");
    await settle();
    assert.equal(scope.preferencesStatus.state, "failed");
    assert.equal(scope.preferences.revision, "2", "cached snapshot stays visible but stale");
    assert.equal(scope.preferencesReady, false);
    assert.equal(await scope.setPreference({ field: "task_dismissal", value: 30 }), false);
    assert.equal(await store.applyPreferences("local", "fleet", []), "failed");
    assert.equal(writes.length, 0, "stale consumer and direct store writes must be refused");
    assert.equal(preferences().length, 2, "terminal failure must not reopen itself");
    store.retryPreferences("local");
    await settle();
    assert.equal(scope.preferencesStatus.state, "loading");
    assert.equal(scope.preferencesReady, false);
    const second = latest();
    value(first, "999"); end(first, "cancelled");
    value(second, "1");
    await settle();
    assert.equal(scope.preferences.revision, "1", "fresh acquisition replaces an older server cache");
    assert.equal(scope.preferencesReady, true);
    for (const reason of ["completed", "cancelled"]) {
      end(latest(), reason);
      await settle();
      assert.equal(scope.preferencesStatus.state, "failed");
      const count = preferences().length;
      await settle();
      assert.equal(preferences().length, count);
      store.retryPreferences("local");
      await settle();
      value(latest(), "3");
      await settle();
      assert.equal(scope.preferencesReady, true);
    }
    const final = latest();
    mounted();
    assert.equal(closes.includes(final), false, "one consumer still owns the stream");
    shared(); shared();
    assert.equal(closes.filter(id => id === final).length, 1);
    assert.equal(store.preferencesCurrent("local"), false);
    assert.equal(store.preferencesStatus.local, undefined);
    value(final, "1000");
    assert.equal(store.preferences.local.revision, "3");

    // Release an opening stream, acquire again, then complete the old open last.
    gate = Promise.withResolvers();
    const delayed = gate;
    const releaseOld = store.watchPreferences("local");
    const old = latest();
    releaseOld();
    gate = null;
    const releaseNew = store.watchPreferences("local");
    await settle();
    const current = latest();
    value(current, "4");
    delayed.resolve();
    await settle();
    assert.equal(closes.includes(old), true, "late superseded open must close");
    end(old, "failed"); value(old, "1001");
    assert.equal(store.preferencesCurrent("local"), true);
    assert.equal(store.preferences.local.revision, "4");
    releaseNew();
    assert.equal(closes.filter(id => id === current).length, 1);

    const releaseRequests = store.watchPreferences("local");
    await settle();
    value(latest(), "10");
    const reacquire = async () => {
      end(latest(), "completed");
      store.retryPreferences("local");
      await settle();
      value(latest(), "1");
    };
    const observed = [];
    readGate = Promise.withResolvers();
    const oldRead = store.readPreferences("local");
    await reacquire();
    readGate.resolve(snapshot("1000"));
    await oldRead;
    observed.push({ request: "get", revision: store.preferences.local.revision });
    readGate = null;

    await reacquire();
    applyGate = Promise.withResolvers();
    const oldWrite = store.applyPreferences("local", "fleet", []);
    await reacquire();
    applyGate.resolve(snapshot("1001"));
    observed.push({ request: "apply", outcome: await oldWrite, revision: store.preferences.local.revision });
    applyGate = null;

    await reacquire();
    store.servers.local = { generation: 1 };
    readGate = Promise.withResolvers();
    const oldGeneration = store.readPreferences("local");
    store.servers.local.generation++;
    readGate.resolve(snapshot("1002"));
    await oldGeneration;
    observed.push({ request: "generation", revision: store.preferences.local.revision });
    readGate = null;

    await reacquire();
    applyGate = Promise.withResolvers();
    const rejectedWrite = store.applyPreferences("local", "fleet", []);
    await reacquire();
    const toastCount = toasts.items.length;
    const readCount = writes.filter(command => command.command === "preferences.get").length;
    applyGate.reject(new Error("Obsolete mutation failure"));
    observed.push({ request: "failed apply", outcome: await rejectedWrite, revision: store.preferences.local.revision,
      toasts: toasts.items.length - toastCount,
      reads: writes.filter(command => command.command === "preferences.get").length - readCount });
    applyGate = null;

    await reacquire();
    applyGate = Promise.withResolvers();
    readGate = Promise.withResolvers();
    const recoveringWrite = store.applyPreferences("local", "fleet", []);
    applyGate.reject(new Error("Projection may have committed"));
    await settle();
    await reacquire();
    const recoveryToastCount = toasts.items.length;
    readGate.resolve(snapshot("1003"));
    observed.push({ request: "recovery get", outcome: await recoveringWrite, revision: store.preferences.local.revision,
      toasts: toasts.items.length - recoveryToastCount });
    applyGate = readGate = null;

    await reacquire();
    applyGate = Promise.withResolvers();
    const scopeVersion = scope.version;
    const scopedWrite = scope.setPreference({ field: "task_dismissal", value: 30 });
    await reacquire();
    applyGate.resolve(snapshot("1004"));
    assert.equal(await scopedWrite, null);
    assert.equal(scope.version, scopeVersion, "obsolete response must not remount current editors");
    assert.equal(scope.error, "");
    assert.deepEqual(scope.results, []);
    assert.equal(scope.busy, false);
    assert.equal(store.preferences.local.revision, "1");
    applyGate = Promise.withResolvers();
    const branchWrite = store.rememberRemoteBranch("local", "github.com/team/repo", { remote: "origin", reference: "refs/remotes/origin/main" }, "fleet");
    await reacquire();
    applyGate.resolve(snapshot("1005"));
    assert.equal(await branchWrite, null);
    assert.equal(store.preferences.local.revision, "1");

    // A changed origin does not revoke the machine's durable write or recovery.
    await reacquire();
    let selectedOrigin = "origin-a";
    applyGate = Promise.withResolvers();
    readGate = Promise.withResolvers();
    const originToastCount = toasts.items.length;
    const originWrite = store.applyPreferences("local", "this_machine", [], "Browser sign-in app", () => selectedOrigin === "origin-a");
    selectedOrigin = "origin-b";
    applyGate.reject(new Error("Projection may have committed for origin A"));
    await settle();
    readGate.resolve(snapshot("12"));
    assert.equal(await originWrite, null, "obsolete origin feedback must be discarded");
    assert.equal(toasts.items.length, originToastCount);
    assert.equal(store.preferences.local.revision, "12", "honest recovery survives a caller owner change");
    applyGate = readGate = null;

    // Scope ownership can change after the recovery read has already started.
    await reacquire();
    let selectedScope = "this_machine";
    applyGate = Promise.withResolvers();
    readGate = Promise.withResolvers();
    const scopeToastCount = toasts.items.length;
    const scopeWrite = store.applyPreferences("local", "this_machine", [], "Preferences", () => selectedScope === "this_machine");
    applyGate.reject(new Error("Projection may have committed before scope switch"));
    await settle();
    selectedScope = "fleet";
    readGate.resolve(snapshot("13"));
    assert.equal(await scopeWrite, null);
    assert.equal(toasts.items.length, scopeToastCount);
    assert.equal(store.preferences.local.revision, "13");
    applyGate = readGate = null;

    await reacquire();
    selectedOrigin = "origin-a";
    applyGate = Promise.withResolvers();
    const committedWrite = store.applyPreferences("local", "this_machine", [], "Browser sign-in app", () => selectedOrigin === "origin-a");
    selectedOrigin = "origin-b";
    applyGate.resolve(snapshot("14"));
    assert.equal(await committedWrite, null);
    assert.equal(store.preferences.local.revision, "14", "a valid committed snapshot belongs to the store even after its caller leaves");
    applyGate = null;

    // A current caller still receives the actual failure; this is not global suppression.
    await reacquire();
    applyGate = Promise.withResolvers();
    const currentToastCount = toasts.items.length;
    const currentWrite = store.applyPreferences("local", "fleet", [], "Preferences", () => true);
    applyGate.reject(new Error("Current preference save failed"));
    assert.equal(await currentWrite, "failed");
    assert.equal(toasts.items.length, currentToastCount + 1);
    applyGate = null;

    const refusedWrites = writes.length;
    assert.equal(await store.applyPreferences("local", "fleet", [], "Preferences", () => false), null);
    assert.equal(writes.length, refusedWrites, "obsolete caller must not dispatch");
    await reacquire();
    value(latest(), "2");
    assert.equal(store.preferences.local.revision, "2", "new stream updates must not be blocked by an old high revision");
    applyGate = null;
    releaseRequests();

    gate = Promise.withResolvers();
    const oldOpen = gate;
    const releaseRejected = store.watchPreferences("local");
    releaseRejected();
    gate = null;
    const releaseReplacement = store.watchPreferences("local");
    await settle();
    value(latest(), "2");
    const openToastCount = toasts.items.length;
    oldOpen.reject(new Error("Obsolete open failure"));
    await settle();
    observed.push({ request: "failed open", revision: store.preferences.local.revision, toasts: toasts.items.length - openToastCount });
    releaseReplacement();
    assert.deepEqual(observed, [
      { request: "get", revision: "1" },
      { request: "apply", outcome: null, revision: "1" },
      { request: "generation", revision: "1" },
      { request: "failed apply", outcome: null, revision: "1", toasts: 0, reads: 0 },
      { request: "recovery get", outcome: null, revision: "1", toasts: 0 },
      { request: "failed open", revision: "2", toasts: 0 },
    ]);
    console.log("PREFERENCE_SUBSCRIPTION_LIFECYCLE_PASS");
  `;
  const child = Bun.spawn([process.execPath, "--preload", "./test/svelte-runes.ts", "-e", source], {
    cwd: new URL("../..", import.meta.url).pathname,
    stdout: "pipe", stderr: "pipe",
  });
  const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
  expect({ code, stderr }).toEqual({ code: 0, stderr: "" });
  expect(stdout).toContain("PREFERENCE_SUBSCRIPTION_LIFECYCLE_PASS");
});
