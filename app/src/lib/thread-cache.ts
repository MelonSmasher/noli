import type { Project, ThreadSummary, TimelineItem, AgentOutput, AgentsListResult, SubagentInfo, MessageQueue } from "@melonsmasher/noli-contracts";
import type { ChildSubmission } from "./child-messages";

// Last known machine inboxes and thread timelines, kept on this device so an
// offline machine's threads stay listed and readable. Best effort: without
// IndexedDB (or on any storage failure) reads miss and writes are dropped;
// the servers remain the source of truth and replace this on reconnect.

/** A machine's inbox as its shell stream last reported it. */
export interface CachedShell {
  projects: Project[];
  threads: ThreadSummary[];
}

/** Rows that changed since the last inbox save. `replace` drops the machine's other rows. */
export interface ShellChange {
  projects: Project[];
  threads: ThreadSummary[];
  removedProjects: string[];
  removedThreads: string[];
  replace: boolean;
}

/** A thread's row and the timeline items loaded for its current conversation. */
export interface CachedThread {
  thread: ThreadSummary;
  /** Oldest first: everything loaded, including earlier pages. Items are immutable: a changed item is a new object. */
  items: TimelineItem[];
  /** Cursor for the page before `items`; `null` when they start the thread. */
  before: string | null;
  queued?: MessageQueue;
}

/** Stored per thread; its items are separate rows keyed `[thread key, item id]`. */
interface ThreadMeta { thread: ThreadSummary; before: string | null; queued?: MessageQueue; ids: string[]; token: string }

/** Offline identity and lifecycle only; live progress and usage remain in memory. */
export type CachedSubagentInfo = Pick<SubagentInfo,
  "id" | "agent" | "description" | "status" | "task" | "state" | "kind" | "live"
  | "definition" | "parent_id" | "created_at" | "model" | "effort">;

export interface CachedChildMetadata {
  roster: Omit<AgentsListResult, "agents"> | null;
  agents: CachedSubagentInfo[];
  transitions: Record<string, { status: string; createdMs: number }[]>;
}

export interface CachedChildHistory {
  pages: AgentOutput[];
  submissions: ChildSubmission[];
  returnedReport?: string;
}

/** Hydration result: metadata plus the ids that have a stored history. Never loads pages. */
export interface CachedChildren extends CachedChildMetadata {
  cachedChildren: string[];
}

const DATABASE = "noli-thread-cache";
const SHELL_ROWS = "shell-rows";
const THREADS = "threads";
const ITEMS = "thread-items";
const CHILDREN = "children";
const CHILD_HISTORIES = "child-histories";
const CHILD_HISTORY_ORDER = "child-history-order";
/** Keep 64 recently saved histories per binding: bounded offline revisits, not the entire agent fleet. */
export const CHILD_HISTORY_RETENTION = 64;

let database: Promise<IDBDatabase> | null = null;
const deletedThreads = new Set<string>();
const machineVersions = new Map<string, number>();
/**
 * What each transcript row last held in storage: items by id (compared by
 * identity, since items are replaced on write), their order, and the encoded
 * metadata. A save writes only items that differ; an unchanged save writes nothing.
 */
const written = new Map<string, { items: Map<string, TimelineItem>; ids: string[]; meta: string; token: string }>();

function childCacheCurrent(viewKey: string): () => boolean {
  const parentKey = viewKey.slice(0, viewKey.lastIndexOf("#"));
  const machineId = parentKey.slice(0, parentKey.indexOf("/"));
  const version = machineVersions.get(machineId) ?? 0;
  return () => !deletedThreads.has(parentKey) && (machineVersions.get(machineId) ?? 0) === version;
}

function open(): Promise<IDBDatabase> {
  if (typeof indexedDB === "undefined") return Promise.reject(new Error("IndexedDB is unavailable."));
  if (!database) {
    const { promise, resolve, reject } = Promise.withResolvers<IDBDatabase>();
    const request = indexedDB.open(DATABASE, 1);
    request.onupgradeneeded = () => {
      for (const name of [SHELL_ROWS, THREADS, ITEMS, CHILDREN, CHILD_HISTORIES, CHILD_HISTORY_ORDER]) request.result.createObjectStore(name);
    };
    request.onsuccess = () => {
      const db = request.result;
      db.onversionchange = () => { db.close(); database = null; };
      resolve(db);
    };
    request.onerror = () => reject(request.error ?? new Error("Could not open the thread cache."));
    request.onblocked = () => reject(new Error("The thread cache is blocked by another window."));
    database = promise.catch((error) => { database = null; throw error; });
  }
  return database;
}

async function write(name: string, run: (store: IDBObjectStore) => IDBRequest | void): Promise<void> {
  try {
    const db = await open();
    const transaction = db.transaction(name, "readwrite");
    const complete = transactionComplete(transaction);
    run(transaction.objectStore(name));
    await complete;
  } catch { /* The cache only helps while offline; the server stays authoritative. */ }
}

const threadKey = (machineId: string, threadId: string) => `${machineId}/${threadId}`;

const isObject = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null;
const isThreadMeta = (value: unknown): value is ThreadMeta =>
  isObject(value) && isObject(value.thread) && Array.isArray(value.ids) && typeof value.token === "string" && (value.before === null || typeof value.before === "string");
const isChildMetadata = (value: unknown): value is CachedChildMetadata => isObject(value) && Array.isArray(value.agents) && isObject(value.transitions);
const isChildHistory = (value: unknown): value is CachedChildHistory => isObject(value) && Array.isArray(value.pages) && Array.isArray(value.submissions);
const shellRange = (machineId: string) => IDBKeyRange.bound([machineId], [machineId, []]);
const itemRange = (key: string) => IDBKeyRange.bound([key], [key, []]);

async function loadShell(machineId: string): Promise<CachedShell | null> {
  try {
    const db = await open();
    const transaction = db.transaction(SHELL_ROWS, "readonly");
    const complete = transactionComplete(transaction);
    const shell: CachedShell = { projects: [], threads: [] };
    const cursor = transaction.objectStore(SHELL_ROWS).openCursor(shellRange(machineId));
    cursor.onsuccess = () => {
      const row = cursor.result;
      if (!row) return;
      const kind = (row.key as string[])[1];
      if (isObject(row.value)) {
        if (kind === "p") shell.projects.push(row.value as unknown as Project);
        else if (kind === "t") shell.threads.push(row.value as unknown as ThreadSummary);
      }
      row.continue();
    };
    await complete;
    return shell.projects.length || shell.threads.length ? shell : null;
  } catch { return null; }
}

async function saveShell(machineId: string, change: ShellChange): Promise<void> {
  if (!change.replace && !change.projects.length && !change.threads.length && !change.removedProjects.length && !change.removedThreads.length) return;
  try {
    const db = await open();
    const transaction = db.transaction(SHELL_ROWS, "readwrite");
    const complete = transactionComplete(transaction);
    const rows = transaction.objectStore(SHELL_ROWS);
    if (change.replace) rows.delete(shellRange(machineId));
    for (const id of change.removedProjects) rows.delete([machineId, "p", id]);
    for (const id of change.removedThreads) rows.delete([machineId, "t", id]);
    for (const project of change.projects) rows.put(project, [machineId, "p", project.id]);
    for (const thread of change.threads) rows.put(thread, [machineId, "t", thread.id]);
    await complete;
  } catch { /* The cache only helps while offline; the server stays authoritative. */ }
}

async function loadThread(machineId: string, threadId: string): Promise<CachedThread | null> {
  const key = threadKey(machineId, threadId);
  try {
    const db = await open();
    // One transaction reads a consistent row and item set.
    const transaction = db.transaction([THREADS, ITEMS], "readonly");
    const complete = transactionComplete(transaction);
    const meta = transaction.objectStore(THREADS).get(key);
    const stored = new Map<string, TimelineItem>();
    const cursor = transaction.objectStore(ITEMS).openCursor(itemRange(key));
    cursor.onsuccess = () => {
      const row = cursor.result;
      if (!row) return;
      if (isObject(row.value)) stored.set((row.key as string[])[1]!, row.value as unknown as TimelineItem);
      row.continue();
    };
    await complete;
    const value: unknown = meta.result;
    if (!isThreadMeta(value) || value.ids.some(id => !stored.has(id))) return null;
    const items = value.ids.map(id => stored.get(id)!);
    written.set(key, { items: new Map(items.map(item => [item.id, item])), ids: value.ids, meta: encodeMeta(value), token: value.token });
    return { thread: value.thread, items, before: value.before, ...(value.queued ? { queued: value.queued } : {}) };
  } catch { return null; }
}

function encodeMeta(value: { thread: ThreadSummary; before: string | null; queued?: MessageQueue }): string {
  return JSON.stringify([value.thread, value.before, value.queued ?? null]);
}

/**
 * Writes only new or replaced items, and the row only when it or the order
 * changed. Another window may have rewritten this transcript since this
 * window's last write, so the diff is decided inside the write transaction:
 * each write stores a fresh token, and when the stored token is not the one
 * this window wrote, the whole transcript is rewritten from `value`.
 */
async function saveThread(machineId: string, threadId: string, value: CachedThread): Promise<void> {
  const key = threadKey(machineId, threadId);
  const ids = value.items.map(item => item.id);
  const kept = new Set(ids);
  const meta = encodeMeta(value);
  try {
    const db = await open();
    const transaction = db.transaction([THREADS, ITEMS], "readwrite");
    const complete = transactionComplete(transaction);
    const threads = transaction.objectStore(THREADS);
    const items = transaction.objectStore(ITEMS);
    const stored = threads.get(key);
    stored.onsuccess = () => {
      const previous = written.get(key);
      const current = isThreadMeta(stored.result) ? stored.result : null;
      const fresh = !!previous?.token && current?.token === previous.token;
      const changed = fresh ? value.items.filter(item => previous!.items.get(item.id) !== item) : value.items;
      const removed = fresh ? [...previous!.items.keys()].filter(id => !kept.has(id)) : [];
      const reordered = !fresh || previous!.ids.length !== ids.length || previous!.ids.some((id, index) => id !== ids[index]);
      if (!changed.length && !removed.length && !reordered && previous!.meta === meta) return;
      const token = crypto.randomUUID();
      if (!fresh) items.delete(itemRange(key));
      for (const id of removed) items.delete([key, id]);
      for (const item of changed) items.put(item, [key, item.id]);
      threads.put({ thread: value.thread, before: value.before, ...(value.queued ? { queued: value.queued } : {}), ids, token } satisfies ThreadMeta, key);
      // An aborted transaction leaves storage without this token, so the next save rewrites everything.
      written.set(key, { items: new Map(value.items.map(item => [item.id, item])), ids, meta, token });
    };
    await complete;
  } catch {
    written.delete(key);
  }
}

async function deleteChildren(prefix: string): Promise<void> {
  try {
    const db = await open();
    const transaction = db.transaction([CHILDREN, CHILD_HISTORIES, CHILD_HISTORY_ORDER], "readwrite");
    const complete = transactionComplete(transaction);
    transaction.objectStore(CHILDREN).delete(IDBKeyRange.bound(prefix, `${prefix}\uffff`));
    transaction.objectStore(CHILD_HISTORIES).delete(IDBKeyRange.bound([prefix], [`${prefix}\uffff`]));
    transaction.objectStore(CHILD_HISTORY_ORDER).delete(IDBKeyRange.bound(prefix, `${prefix}\uffff`));
    await complete;
  } catch { /* Best-effort eviction, like the other cache operations. */ }
}

function transactionComplete(transaction: IDBTransaction): Promise<void> {
  const { promise, resolve, reject } = Promise.withResolvers<void>();
  transaction.oncomplete = () => resolve();
  transaction.onerror = transaction.onabort = () => reject(transaction.error ?? new Error("Thread cache transaction failed."));
  return promise;
}

export const threadCache = {
  loadShell,
  saveShell,
  loadThread,
  saveThread,
  async loadChildren(viewKey: string): Promise<CachedChildren | null> {
    const current = childCacheCurrent(viewKey);
    if (!current()) return null;
    try {
      const db = await open();
      if (!current()) return null;
      // One transaction gives hydration consistent metadata and history keys, never history values.
      const transaction = db.transaction([CHILDREN, CHILD_HISTORIES], "readonly");
      const complete = transactionComplete(transaction);
      const metadata = transaction.objectStore(CHILDREN).get(viewKey);
      const keys = transaction.objectStore(CHILD_HISTORIES).getAllKeys(itemRange(viewKey));
      await complete;
      if (!current()) return null;
      const value: unknown = metadata.result;
      const cachedChildren = keys.result.map(key => (key as string[])[1]!);
      if (isChildMetadata(value)) return { ...value, cachedChildren };
      return cachedChildren.length ? { roster: null, agents: [], transitions: {}, cachedChildren } : null;
    } catch { return null; }
  },
  async loadChildHistory(viewKey: string, id: string): Promise<CachedChildHistory | null> {
    const current = childCacheCurrent(viewKey);
    if (!current()) return null;
    try {
      const db = await open();
      if (!current()) return null;
      const transaction = db.transaction(CHILD_HISTORIES, "readonly");
      const complete = transactionComplete(transaction);
      const request = transaction.objectStore(CHILD_HISTORIES).get([viewKey, id]);
      await complete;
      return current() && isChildHistory(request.result) ? request.result : null;
    } catch { return null; }
  },
  saveChildMetadata(viewKey: string, metadata: CachedChildMetadata): Promise<void> {
    const current = childCacheCurrent(viewKey);
    // Check inside the transaction too: opening IndexedDB can outlive deletion.
    return write(CHILDREN, (store) => { if (current()) return store.put(metadata, viewKey); });
  },
  async saveChildHistory(viewKey: string, id: string, history: CachedChildHistory): Promise<void> {
    const current = childCacheCurrent(viewKey);
    if (!current()) return;
    try {
      const db = await open();
      if (!current()) return;
      // Serialize retention with the history write, including saves from other windows.
      const transaction = db.transaction([CHILD_HISTORIES, CHILD_HISTORY_ORDER], "readwrite");
      const complete = transactionComplete(transaction);
      const histories = transaction.objectStore(CHILD_HISTORIES);
      const order = transaction.objectStore(CHILD_HISTORY_ORDER);
      const stored = order.get(viewKey);
      stored.onsuccess = () => {
        if (!current()) return;
        // The order record is bounded, so each save touches at most 64 ids and one eviction.
        const previous = (stored.result as string[] | undefined) ?? [];
        const ids = previous.filter(saved => saved !== id);
        ids.push(id);
        histories.put(history, [viewKey, id]);
        if (ids.length > CHILD_HISTORY_RETENTION) histories.delete([viewKey, ids.shift()!]);
        order.put(ids, viewKey);
      };
      await complete;
    } catch { /* The cache only helps while offline; the server stays authoritative. */ }
  },
  async deleteThread(machineId: string, threadId: string): Promise<void> {
    const key = threadKey(machineId, threadId);
    deletedThreads.add(key);
    written.delete(key);
    try {
      const db = await open();
      const transaction = db.transaction([THREADS, ITEMS], "readwrite");
      const complete = transactionComplete(transaction);
      transaction.objectStore(THREADS).delete(key);
      transaction.objectStore(ITEMS).delete(itemRange(key));
      await complete;
    } catch { /* Best-effort eviction, like the other cache operations. */ }
    await deleteChildren(`${key}#`);
  },
  /** A removed machine leaves nothing behind. */
  async forgetMachine(machineId: string): Promise<void> {
    machineVersions.set(machineId, (machineVersions.get(machineId) ?? 0) + 1);
    for (const key of written.keys()) if (key.startsWith(`${machineId}/`)) written.delete(key);
    await write(SHELL_ROWS, (store) => store.delete(shellRange(machineId)));
    await write(THREADS, (store) => store.delete(IDBKeyRange.bound(`${machineId}/`, `${machineId}/\uffff`)));
    await write(ITEMS, (store) => store.delete(IDBKeyRange.bound([`${machineId}/`], [`${machineId}/\uffff`])));
    await deleteChildren(`${machineId}/`);
  },
};
