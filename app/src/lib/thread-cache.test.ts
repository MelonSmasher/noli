import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import type { CachedChildHistory, CachedChildMetadata, threadCache } from "./thread-cache";
import type * as CacheModule from "./thread-cache";
import type { AgentOutput, ThreadSummary, TimelineItem } from "@melonsmasher/noli-contracts";

type Key = string | Key[];
type Range = { lower: Key; upper: Key };
type Row = { key: Key; value: unknown };
type Request = { result?: unknown; onsuccess?: () => void };

function compare(a: Key, b: Key): number {
  if (typeof a === "string") return typeof b === "string" ? (a < b ? -1 : a > b ? 1 : 0) : -1;
  if (typeof b === "string") return 1;
  for (let index = 0; index < Math.min(a.length, b.length); index++) {
    const order = compare(a[index]!, b[index]!);
    if (order) return order;
  }
  return a.length - b.length;
}

// Model the IndexedDB boundary, not cache policy: requests run in transaction
// order, cursors deliver async events, and reads/writes cross a clone boundary.
// The real module is uniquely imported because store tests mock its usual URL.
async function delayedCache(histories: Row[] = [], children: Row[] = []) {
  const originalDatabase = globalThis.indexedDB;
  const originalRange = globalThis.IDBKeyRange;
  const stores = new Map<string, Map<string, Row>>();
  let version = 0;
  const opened = Promise.withResolvers<void>();
  let transactions = Promise.resolve();
  const puts: { store: string; key: Key }[] = [];
  const requests: { store: string; operation: string; key?: Key | Range }[] = [];
  const db = {
    objectStoreNames: { contains: (name: string) => stores.has(name) },
    createObjectStore(name: string) {
      const rows = name === "child-histories" ? histories : name === "children" ? children : [];
      stores.set(name, new Map(rows.map(row => [JSON.stringify(row.key), structuredClone(row)])));
    },
    close() {},
    transaction(_names: string | string[]) {
      const operations: (() => void)[] = [];
      const done = Promise.withResolvers<void>();
      const transaction = {
        oncomplete: undefined as (() => void) | undefined,
        objectStore(name: string) {
          const values = stores.get(name)!;
          const enqueue = (run: () => unknown): Request => {
            const request: Request = {};
            operations.push(() => { request.result = run(); request.onsuccess?.(); });
            return request;
          };
          const put = (value: unknown, key: Key) => {
            // IndexedDB clones synchronously at put(), before commit.
            const copy = structuredClone(value);
            puts.push({ store: name, key: structuredClone(key) });
            requests.push({ store: name, operation: "put", key: structuredClone(key) });
            return enqueue(() => { values.set(JSON.stringify(key), { key, value: copy }); return key; });
          };
          const cursor = (keysOnly: boolean, range?: Range) => {
            requests.push({ store: name, operation: keysOnly ? "openKeyCursor" : "openCursor", key: range });
            const request: Request = {};
            let rows: Row[] | undefined;
            let index = 0;
            const advance = () => {
              rows ??= [...values.values()].filter(row => !range || (compare(row.key, range.lower) >= 0 && compare(row.key, range.upper) <= 0)).sort((a, b) => compare(a.key, b.key));
              const row = rows[index++];
              request.result = row ? {
                key: structuredClone(row.key),
                ...(!keysOnly ? { value: structuredClone(row.value) } : {}),
                update: (value: unknown) => put(value, row.key),
                delete: () => enqueue(() => { values.delete(JSON.stringify(row.key)); }),
                continue: () => operations.push(advance),
              } : null;
              request.onsuccess?.();
            };
            operations.push(advance);
            return request;
          };
          return {
            get: (key: Key) => {
              requests.push({ store: name, operation: "get", key });
              return enqueue(() => structuredClone(values.get(JSON.stringify(key))?.value));
            },
            getAllKeys: (range?: Range) => {
              requests.push({ store: name, operation: "getAllKeys", key: range });
              return enqueue(() => [...values.values()].filter(row => !range || (compare(row.key, range.lower) >= 0 && compare(row.key, range.upper) <= 0)).sort((a, b) => compare(a.key, b.key)).map(row => structuredClone(row.key)));
            },
            put,
            delete: (key: Key | Range) => {
              requests.push({ store: name, operation: "delete", key });
              return enqueue(() => {
                if (typeof key === "string" || Array.isArray(key)) values.delete(JSON.stringify(key));
                else for (const [encoded, row] of values) if (compare(row.key, key.lower) >= 0 && compare(row.key, key.upper) <= 0) values.delete(encoded);
              });
            },
            openCursor: (range?: Range) => cursor(false, range),
            openKeyCursor: (range?: Range) => cursor(true, range),
          };
        },
        done: done.promise,
      };
      transactions = transactions.then(async () => {
        while (operations.length) { operations.shift()!(); await Promise.resolve(); }
        transaction.oncomplete?.();
        done.resolve();
      });
      return transaction;
    },
  };
  globalThis.indexedDB = {
    open(_name: string, requestedVersion: number) {
      const request: { result: typeof db; transaction?: { done: Promise<void> }; onupgradeneeded?: (event: { oldVersion: number }) => void; onsuccess?: () => void } = { result: db };
      void opened.promise.then(async () => {
        if (version < requestedVersion) {
          request.transaction = db.transaction([...stores.keys()]);
          request.onupgradeneeded?.({ oldVersion: version });
          await request.transaction.done;
          version = requestedVersion;
        }
        request.onsuccess?.();
      });
      return request;
    },
  } as unknown as IDBFactory;
  globalThis.IDBKeyRange = { bound: (lower: Key, upper: Key) => ({ lower, upper }) } as unknown as typeof IDBKeyRange;
  const source = await readFile(new URL("./thread-cache.ts", import.meta.url), "utf8");
  const javascript = new Bun.Transpiler({ loader: "ts" }).transformSync(source);
  const reopenModule = async () => {
    const moduleUrl = `data:text/javascript;base64,${Buffer.from(`${javascript}\n// ${crypto.randomUUID()}`).toString("base64")}`;
    return await import(moduleUrl) as typeof CacheModule;
  };
  const loaded = await reopenModule();
  return {
    cache: loaded.threadCache, reopen: async () => (await reopenModule()).threadCache,
    retention: loaded.CHILD_HISTORY_RETENTION, puts, requests,
    ready: () => opened.resolve(),
    rows: (name: string) => [...(stores.get(name)?.values() ?? [])],
    dispose() { globalThis.indexedDB = originalDatabase; globalThis.IDBKeyRange = originalRange; },
  };
}

const metadata: CachedChildMetadata = { roster: null, agents: [], transitions: {} };
function history(id: string, text: string): CachedChildHistory {
  return {
    pages: [{ agent_id: id, text, spans: [], next_offset: null } as unknown as AgentOutput],
    submissions: [{ id: `you:${id}`, createdMs: 1, text: "keep this message", delivery: "steer", afterCreatedMs: 0, existingUserIds: [] }],
    returnedReport: `report:${text}`,
  };
}

async function seed(cache: typeof threadCache, view: string) {
  await cache.saveChildMetadata(view, metadata);
  await cache.saveChildHistory(view, "one", history("one", "first"));
  await cache.saveChildHistory(view, "two", history("two", "second"));
}

test("hydration reads metadata and history keys without reading any history values", async () => {
  const harness = await delayedCache();
  try {
    harness.ready();
    const view = "machine/parent#binding";
    await seed(harness.cache, view);
    await seed(harness.cache, "machine/neighbor#binding");
    const reopened = await harness.reopen();
    harness.requests.length = 0;
    expect(await reopened.loadChildren(view)).toEqual({ ...metadata, cachedChildren: ["one", "two"] });
    expect(harness.requests).toEqual([
      { store: "children", operation: "get", key: view },
      { store: "child-histories", operation: "getAllKeys", key: { lower: [view], upper: [view, []] } },
    ]);
    // Positive control: the same log sees the value read when one child is selected.
    harness.requests.length = 0;
    expect(await reopened.loadChildHistory(view, "two")).toEqual(history("two", "second"));
    expect(harness.requests).toEqual([{ store: "child-histories", operation: "get", key: [view, "two"] }]);
  } finally { harness.dispose(); }
});

test("on-demand history loading validates a single value and works without metadata", async () => {
  const view = "machine/parent#binding";
  const saved = history("valid", "offline");
  const harness = await delayedCache([
    { key: [view, "valid"], value: saved },
    { key: [view, "invalid"], value: { pages: saved.pages } },
  ]);
  try {
    harness.ready();
    expect(await harness.cache.loadChildren(view)).toEqual({ ...metadata, cachedChildren: ["invalid", "valid"] });
    for (const [id, expected] of [["valid", saved], ["invalid", null], ["missing", null]] as const) {
      harness.requests.length = 0;
      expect(await harness.cache.loadChildHistory(view, id)).toEqual(expected);
      expect(harness.requests).toEqual([{ store: "child-histories", operation: "get", key: [view, id] }]);
    }
    expect(await harness.cache.loadChildHistory("machine/parent#other", "valid")).toBeNull();
  } finally { harness.dispose(); }
});

test("retention evicts by last save across windows with one bounded index update and at most one delete", async () => {
  const harness = await delayedCache();
  try {
    harness.ready();
    const view = "machine/parent#binding";
    const other = "machine/parent#other";
    await seed(harness.cache, other);
    await harness.cache.saveChildMetadata(view, metadata);
    const secondWindow = await harness.reopen();
    const expected: string[] = [];
    expect(harness.retention).toBeGreaterThan(1);
    expect(harness.retention).toBeLessThan(377);
    for (let index = 0; index < 377; index++) {
      const id = `child-${index}`;
      const cache = index % 2 ? secondWindow : harness.cache;
      harness.requests.length = 0;
      await cache.saveChildHistory(view, id, history(id, id));
      expected.push(id);
      const evicted = expected.length > harness.retention ? expected.shift() : undefined;
      expect(harness.requests).toEqual([
        { store: "child-history-order", operation: "get", key: view },
        { store: "child-histories", operation: "put", key: [view, id] },
        ...(evicted ? [{ store: "child-histories", operation: "delete", key: [view, evicted] }] : []),
        { store: "child-history-order", operation: "put", key: view },
      ]);
      expect(harness.rows("child-history-order").find(row => row.key === view)?.value).toEqual(expected);
    }
    const oldest = expected.shift()!;
    await secondWindow.saveChildHistory(view, oldest, history(oldest, "saved again"));
    expected.push(oldest);
    await harness.cache.saveChildHistory(view, "newest", history("newest", "newest"));
    const evicted = expected.shift()!;
    expected.push("newest");
    const reopened = await harness.reopen();
    expect((await reopened.loadChildren(view))?.cachedChildren).toEqual([...expected].sort());
    expect(await reopened.loadChildHistory(view, evicted)).toBeNull();
    expect(await reopened.loadChildHistory(view, oldest)).toEqual(history(oldest, "saved again"));
    expect(await reopened.loadChildHistory(view, "newest")).toEqual(history("newest", "newest"));
    expect(await reopened.loadChildren(other)).toEqual({ ...metadata, cachedChildren: ["one", "two"] });
    expect(harness.rows("child-histories")).toHaveLength(harness.retention + 2);
  } finally { harness.dispose(); }
});

test("metadata writes never serialize histories, and reopening preserves both siblings", async () => {
  const harness = await delayedCache();
  try {
    harness.ready();
    const view = "machine/parent#binding";
    await seed(harness.cache, view);
    harness.puts.length = 0;
    for (let index = 0; index < 20; index++) await harness.cache.saveChildMetadata(view, { ...metadata, transitions: { one: [{ status: "running", createdMs: index }] } });
    expect(harness.puts).toHaveLength(20);
    expect(harness.puts.every(put => put.store === "children")).toBe(true);
    expect(harness.rows("children")[0]!.value).not.toHaveProperty("children");
    const reopened = await harness.reopen();
    expect(await reopened.loadChildren(view)).toEqual({ ...metadata, transitions: { one: [{ status: "running", createdMs: 19 }] }, cachedChildren: ["one", "two"] });
    harness.puts.length = 0;
    await reopened.saveChildHistory(view, "one", history("one", "new first"));
    expect(harness.puts).toEqual([{ store: "child-histories", key: [view, "one"] }, { store: "child-history-order", key: view }]);
    expect(await reopened.loadChildHistory(view, "one")).toEqual(history("one", "new first"));
    expect(await reopened.loadChildHistory(view, "two")).toEqual(history("two", "second"));
  } finally { harness.dispose(); }
});

test("compact metadata preserves lifecycle fields and roster controls without duplicate agents or progress", async () => {
  const harness = await delayedCache();
  try {
    harness.ready();
    const view = "machine/parent#binding";
    const saved: CachedChildMetadata = {
      roster: {
        capabilities: {},
        definitions: [],
        discovery: { status: "not_requested", detail: "", pending: [], restored: [] },
      },
      agents: [{
        id: "child", agent: "worker", description: "Offline child", status: "completed", task: "Retained task",
        state: "parked", kind: "sub", live: false, definition: "worker", parent_id: "root",
        created_at: 42, model: "model", effort: "high",
      }],
      transitions: { child: [{ status: "completed", createdMs: 43 }] },
    };
    await harness.cache.saveChildMetadata(view, saved);
    expect(harness.rows("children")).toEqual([{ key: view, value: saved }]);
    const reopened = await harness.reopen();
    expect(await reopened.loadChildren(view)).toEqual({ ...saved, cachedChildren: [] });
    expect(saved.roster).not.toHaveProperty("agents");
    expect(Object.keys(saved.agents[0]!).sort()).toEqual([
      "agent", "created_at", "definition", "description", "effort", "id", "kind", "live", "model",
      "parent_id", "state", "status", "task",
    ]);
  } finally { harness.dispose(); }
});

test("a metadata or history save waiting for IndexedDB cannot resurrect a deleted parent", async () => {
  const view = "machine/parent#binding";
  const harness = await delayedCache([{ key: [view, "one"], value: history("one", "old") }], [{ key: view, value: metadata }]);
  try {
    const staleMetadata = harness.cache.saveChildMetadata(view, metadata);
    const staleHistory = harness.cache.saveChildHistory(view, "one", history("one", "late"));
    const staleLoad = harness.cache.loadChildren(view);
    const staleChild = harness.cache.loadChildHistory(view, "one");
    const deletion = harness.cache.deleteThread("machine", "parent");
    harness.ready();
    await Promise.all([staleMetadata, staleHistory, deletion]);
    expect(await staleLoad).toBeNull();
    expect(await staleChild).toBeNull();
    await harness.cache.saveChildMetadata("machine/parent#other", metadata);
    await harness.cache.saveChildHistory("machine/parent#other", "one", history("one", "late"));
    expect(harness.rows("children")).toEqual([]);
    expect(harness.rows("child-histories")).toEqual([]);
    expect(harness.rows("child-history-order")).toEqual([]);
    expect(await (await harness.reopen()).loadChildren(view)).toBeNull();
  } finally { harness.dispose(); }
});

test("machine removal invalidates pending metadata, histories and loads while keeping another machine", async () => {
  const harness = await delayedCache();
  try {
    const pending = [
      harness.cache.saveChildMetadata("removed/parent#binding", metadata),
      harness.cache.saveChildHistory("removed/parent#binding", "one", history("one", "late")),
      harness.cache.saveChildMetadata("kept/parent#binding", metadata),
      harness.cache.saveChildHistory("kept/parent#binding", "one", history("one", "kept")),
    ];
    const staleLoad = harness.cache.loadChildren("removed/parent#binding");
    const staleChild = harness.cache.loadChildHistory("removed/parent#binding", "one");
    const deletion = harness.cache.forgetMachine("removed");
    harness.ready();
    await Promise.all([...pending, deletion]);
    expect(await staleLoad).toBeNull();
    expect(await staleChild).toBeNull();
    const reopened = await harness.reopen();
    expect(await reopened.loadChildren("removed/parent#binding")).toBeNull();
    expect(await reopened.loadChildHistory("kept/parent#binding", "one")).toEqual(history("one", "kept"));
    expect(harness.rows("children")).toHaveLength(1);
    expect(harness.rows("child-histories")).toHaveLength(1);
    expect(harness.rows("child-history-order").map(row => row.key)).toEqual(["kept/parent#binding"]);
  } finally { harness.dispose(); }
});

test("binding keys isolate identical child ids and deletion removes all parent bindings only", async () => {
  const harness = await delayedCache();
  try {
    harness.ready();
    for (const view of ["machine/parent#one", "machine/parent#two", "machine/neighbor#one"]) {
      await seed(harness.cache, view);
      await harness.cache.saveChildHistory(view, "one", history("one", view));
    }
    expect(await harness.cache.loadChildHistory("machine/parent#one", "one")).toEqual(history("one", "machine/parent#one"));
    expect(await harness.cache.loadChildHistory("machine/parent#two", "one")).toEqual(history("one", "machine/parent#two"));
    // Writes whose transaction is already queued must also be evicted.
    const pending = harness.cache.saveChildHistory("machine/parent#one", "one", history("one", "pending"));
    await Promise.resolve();
    await harness.cache.deleteThread("machine", "parent");
    await pending;
    const reopened = await harness.reopen();
    expect(await reopened.loadChildren("machine/parent#one")).toBeNull();
    expect(await reopened.loadChildren("machine/parent#two")).toBeNull();
    expect(await reopened.loadChildHistory("machine/neighbor#one", "one")).toEqual(history("one", "machine/neighbor#one"));
    expect(harness.rows("children")).toHaveLength(1);
    expect(harness.rows("child-histories")).toHaveLength(2);
    expect(harness.rows("child-history-order").map(row => row.key)).toEqual(["machine/neighbor#one"]);
  } finally { harness.dispose(); }
});

test("transcript saves write only new or replaced items, and nothing when unchanged", async () => {
  const harness = await delayedCache();
  try {
    harness.ready();
    const item = (id: string, text: string) => ({ id, binding_id: "b", created_ms: 1, on_path: true, body: { kind: "user_message", text } }) as unknown as TimelineItem;
    const thread = { id: "t", revision: 1, title: "T" } as unknown as ThreadSummary;
    const first = item("one", "first"), second = item("two", "second");
    await harness.cache.saveThread("machine", "t", { thread, items: [first, second], before: null });
    expect(harness.puts.filter(put => put.store === "thread-items")).toHaveLength(2);
    harness.puts.length = 0;
    // The same row and items again: no transaction writes anything.
    await harness.cache.saveThread("machine", "t", { thread, items: [first, second], before: null });
    expect(harness.puts).toEqual([]);
    // A streamed replacement of one item writes that item and the row only.
    const edited = item("two", "second, edited");
    await harness.cache.saveThread("machine", "t", { thread, items: [first, edited], before: null });
    expect(harness.puts).toEqual([{ store: "thread-items", key: ["machine/t", "two"] }, { store: "threads", key: "machine/t" }]);
    const reopened = await harness.reopen();
    expect((await reopened.loadThread("machine", "t"))?.items).toEqual([first, edited]);
    await reopened.deleteThread("machine", "t");
    expect(harness.rows("thread-items")).toEqual([]);
  } finally { harness.dispose(); }
});

test("a window whose baseline another window replaced rewrites the whole transcript, even when its own copy is unchanged", async () => {
  const harness = await delayedCache();
  try {
    harness.ready();
    const item = (id: string, text: string) => ({ id, binding_id: "b", created_ms: 1, on_path: true, body: { kind: "user_message", text } }) as unknown as TimelineItem;
    const thread = { id: "t", revision: 1, title: "T" } as unknown as ThreadSummary;
    const windowA = harness.cache, windowB = await harness.reopen();
    const one = item("one", "first"), two = item("two", "second");
    await windowA.saveThread("machine", "t", { thread, items: [one, two], before: null });
    // Window B holds a shorter loaded window and removes `one` from storage.
    await windowB.saveThread("machine", "t", { thread, items: [two], before: "cursor" });
    // A changes only `two`; its stale baseline must not leave metadata naming a missing `one`.
    const edited = item("two", "edited");
    await windowA.saveThread("machine", "t", { thread, items: [one, edited], before: null });
    expect((await (await harness.reopen()).loadThread("machine", "t"))?.items).toEqual([one, edited]);
    // An unchanged save after another window's rewrite restores this window's transcript too.
    await windowB.saveThread("machine", "t", { thread, items: [two], before: "cursor" });
    await windowA.saveThread("machine", "t", { thread, items: [one, edited], before: null });
    expect((await (await harness.reopen()).loadThread("machine", "t"))?.items).toEqual([one, edited]);
  } finally { harness.dispose(); }
});

