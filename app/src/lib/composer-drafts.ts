import type { ImageAttachment } from "@melonsmasher/noli-contracts";

export interface EditorReplacement {
  text: string;
}

export interface ComposerDraft {
  text: string;
  images: ImageAttachment[];
  editorReplacement: EditorReplacement | null;
  loading: boolean;
  saving: boolean;
  error: string | null;
  attachmentError: string;
  reading: number;
  textVersion: number;
  imagesVersion: number;
}

type RecordValue = { text: string; images: ImageAttachment[] };
type Entry = {
  key: string;
  hydrationKey: string;
  previousKeys: Set<string>;
  draft: ComposerDraft;
  aliases: Set<ComposerDraft>;
  textRevision: number;
  imagesRevision: number;
  loaded: boolean;
  deleted: boolean;
  pending: number;
  ready: Promise<void>;
};

/** The first binding cannot be resolved now (its machine is offline); drafts still load and save under their own key. */
export class DeferredBinding extends Error {}

type StorageFailure = "open-failed" | "request-failed" | "transaction-failed" | "transaction-aborted" | "connection-invalidated";

function storageFailure(stage: StorageFailure, error: unknown, fallback = "UnknownError"): Error {
  // Exception messages (and arbitrary names) can contain keys or user data.
  let name = fallback;
  if (error instanceof DOMException) {
    switch (error.name) {
      case "AbortError": case "ConstraintError": case "DataCloneError": case "DataError":
      case "InvalidAccessError": case "InvalidStateError": case "NotFoundError":
      case "QuotaExceededError": case "ReadOnlyError": case "SecurityError":
      case "TransactionInactiveError": case "UnknownError": case "VersionError":
        name = error.name;
    }
  }
  const action = stage === "connection-invalidated"
    ? "Retry saving to reopen local storage."
    : "Retry saving. If it keeps failing, keep this window open and copy your text and retain your attachments before restarting.";
  return new Error(`Local draft storage ${stage} (${name}). ${action}`);
}

// One queue orders reads, writes, first-binding moves, and deletion. Mutations
// are enqueued by input handlers, not an effect/unmount, so navigation cannot
// drop the last keystroke. Images live in IndexedDB, never localStorage.
export class ComposerDrafts {
  #entries = new Map<string, Entry>();
  #byDraft = new WeakMap<ComposerDraft, Entry>();
  #deleted = new Set<string>();
  #queue: Promise<unknown> = Promise.resolve();
  #database: Promise<IDBDatabase> | null = null;
  #all = new Set<Entry>();
  #firstBindings = new Map<string, Promise<string>>();
  #attachments = new Map<Promise<void>, ComposerDraft>();
  #cleanup = new Set<string>();
  #cleanupError: string | null = null;
  // Versions identify mutations across entries, including before first binding.
  // Independent per-draft counters can equate a submitted value with a later edit.
  #mutationVersion = 0;


  constructor(
    private create: () => ComposerDraft,
    private firstBinding: (machineId: string, threadId: string) => Promise<string>,
    private cleanupChanged: (error: string | null) => void,
  ) {}

  #db(): Promise<IDBDatabase> {
    if (!this.#database) {
      const { promise, resolve, reject } = Promise.withResolvers<IDBDatabase>();
      this.#database = promise;
      const invalidate = () => { if (this.#database === promise) this.#database = null; };
      const fail = (error: Error) => { invalidate(); reject(error); };
      try {
        const request = indexedDB.open("noli-composer-drafts", 1);
        request.onupgradeneeded = () => request.result.createObjectStore("drafts");
        request.onsuccess = () => {
          const db = request.result;
          // A blocked open can finish after it was rejected and retried.
          if (this.#database !== promise) { db.close(); return; }
          db.onclose = invalidate;
          db.onversionchange = () => { db.close(); invalidate(); };
          resolve(db);
        };
        request.onerror = () => fail(storageFailure("open-failed", request.error));
        request.onblocked = () => fail(new Error("Draft storage is blocked by another application window. Close it and retry."));
      } catch (error) { fail(storageFailure("open-failed", error)); }
      return promise;
    }
    return this.#database;
  }

  #enqueue<T>(run: () => Promise<T>): Promise<T> {
    const result = this.#queue.then(run);
    this.#queue = result.catch(() => {});
    return result;
  }

  async #transaction<T>(mode: IDBTransactionMode, run: (store: IDBObjectStore, set: (value: T) => void) => void): Promise<T> {
    const connection = this.#db();
    const db = await connection;
    let transaction: IDBTransaction;
    try { transaction = db.transaction("drafts", mode); }
    catch (error) {
      if (error instanceof DOMException && error.name === "InvalidStateError") {
        db.close();
        if (this.#database === connection) this.#database = null;
        throw storageFailure("connection-invalidated", error);
      }
      throw storageFailure("transaction-failed", error);
    }
    const { promise, resolve, reject } = Promise.withResolvers<T>();
    let value: T;
    let failure: Error | undefined;
    transaction.oncomplete = () => resolve(value);
    // Request errors bubble before transaction.error is populated. Retain only
    // the safe category, and wait for abort before advancing the write queue.
    transaction.onerror = (event) => {
      failure ??= storageFailure("request-failed", event.target instanceof IDBRequest ? event.target.error : transaction.error);
    };
    transaction.onabort = () => reject(failure ?? storageFailure("transaction-aborted", transaction.error, "AbortError"));
    try { run(transaction.objectStore("drafts"), (result) => { value = result; }); }
    catch (error) {
      failure = storageFailure("request-failed", error);
      try { transaction.abort(); } catch { reject(failure); }
    }
    return promise;
  }

  #value(entry: Entry): RecordValue {
    // Explicit plain objects: Svelte proxies cannot be structured-cloned.
    return { text: entry.draft.text, images: entry.draft.images.map((image) => ({ ...image })) };
  }

  #error(entry: Entry, error: unknown): void {
    if (!entry.deleted) entry.draft.error = `Draft not saved: ${error instanceof Error ? error.message : String(error)}`;
  }

  get(key: string): ComposerDraft {
    const existing = this.#entries.get(key);
    if (existing) return existing.draft;
    const unboundKey = key.slice(0, key.lastIndexOf("#") + 1);
    const draft = this.create();
    const entry: Entry = { key, hydrationKey: key, previousKeys: new Set(), draft, aliases: new Set([draft]), textRevision: 0, imagesRevision: 0, loaded: false, deleted: this.#deleted.has(unboundKey), pending: 0, ready: Promise.resolve() };
    this.#entries.set(key, entry);
    this.#byDraft.set(draft, entry);
    this.#all.add(entry);
    this.#hydrate(entry, unboundKey);
    return draft;
  }

  #hydrate(entry: Entry, unboundKey: string): void {
    entry.draft.loading = true;
    // Offline, the bound draft is still readable and writable; association reruns on a later thread update.
    const binding = entry.key === unboundKey ? Promise.resolve("") : this.associate(unboundKey).catch((error) => {
      if (!(error instanceof DeferredBinding)) throw error;
      return "";
    });
    entry.ready = binding.then(() => this.#enqueue(async () => {
      const sourceKey = entry.hydrationKey;
      if (entry.deleted) return;
      const value = await this.#transaction<RecordValue | undefined>("readwrite", (store, set) => {
        const request = store.get(sourceKey);
        request.onsuccess = () => set(request.result);
      });
      if (entry.deleted) return;
      if (value) {
        if (entry.textRevision === 0) entry.draft.text = value.text;
        if (entry.imagesRevision === 0) entry.draft.images = value.images;
      }
      entry.loaded = true;
      // A successful read is not a successful save of edits made during loading.
      if (!entry.textRevision && !entry.imagesRevision && !entry.previousKeys.size) entry.draft.error = null;
    })).catch((error) => this.#error(entry, error)).finally(() => { entry.draft.loading = false; });
    // Preserve edits made before the read completes, without overwriting the
    // untouched field with its initial empty value.
    void entry.ready.then(() => {
      if (entry.loaded && (entry.textRevision || entry.imagesRevision || entry.previousKeys.size)) this.#persist(entry);
    });
  }

  #persist(entry: Entry): void {
    entry.pending++;
    entry.draft.saving = true;
    void this.#enqueue(async () => {
      if (entry.deleted || !entry.loaded) return;
      const targetKey = entry.key;
      const previousKeys = [...entry.previousKeys];
      const value = this.#value(entry);
      await this.#transaction<void>("readwrite", (store) => {
        if (value.text || value.images.length) store.put(value, targetKey);
        else store.delete(targetKey);
        for (const previous of previousKeys) store.delete(previous);
      });
      for (const previous of previousKeys) entry.previousKeys.delete(previous);
      entry.hydrationKey = targetKey;
      entry.draft.error = null;
    }).catch((error) => this.#error(entry, error)).finally(() => {
      entry.pending--;
      entry.draft.saving = entry.pending > 0;
    });
  }

  text(draft: ComposerDraft, text: string): void {
    const entry = this.#byDraft.get(draft)!;
    if (entry.deleted) return;
    entry.textRevision++;
    const version = ++this.#mutationVersion;
    for (const alias of entry.aliases) { alias.textVersion = version; alias.text = text; }
    this.#persist(entry);
  }

  images(draft: ComposerDraft, images: ImageAttachment[]): void {
    const entry = this.#byDraft.get(draft)!;
    if (entry.deleted) return;
    entry.imagesRevision++;
    const version = ++this.#mutationVersion;
    for (const alias of entry.aliases) { alias.imagesVersion = version; alias.images = images; }
    this.#persist(entry);
  }

  async ready(draft: ComposerDraft): Promise<boolean> {
    const entry = this.#byDraft.get(draft)!;
    await entry.ready;
    return entry.loaded && !entry.deleted;
  }

  retry(draft: ComposerDraft): void {
    const entry = this.#byDraft.get(draft)!;
    if (entry.deleted || draft.loading) return;
    if (entry.loaded) this.#persist(entry);
    else this.#hydrate(entry, entry.key.slice(0, entry.key.lastIndexOf("#") + 1));
  }

  /** A submitted projectless draft acquires a real thread identity without losing input. */
  async move(draft: ComposerDraft, targetKey: string): Promise<void> {
    const entry = this.#byDraft.get(draft)!;
    await entry.ready;
    if (!entry.loaded || entry.deleted) throw new Error(draft.error ?? "Could not read the chat draft.");
    if (entry.key === targetKey) return;
    this.#entries.delete(entry.key);
    entry.previousKeys.add(entry.key);
    entry.key = targetKey;
    this.#entries.set(targetKey, entry);
    this.#persist(entry);
    await this.#queue;
    if (draft.error) throw new Error(draft.error);
  }

  async associate(prefix: string): Promise<string> {
    let resolution = this.#firstBindings.get(prefix);
    if (!resolution) {
      const [machineId, threadId] = prefix.slice(0, -1).split("/");
      resolution = this.firstBinding(machineId!, threadId!).then(async (initial) => {
        if (this.#deleted.has(prefix)) return initial;
        const target = `${prefix}${initial}`;
        const unbound = this.#entries.get(prefix);
        if (unbound) {
          await unbound.ready;
          // A bound retry must also retry the now-hidden unbound prerequisite.
          if (!unbound.loaded && !unbound.deleted) {
            this.#hydrate(unbound, prefix);
            await unbound.ready;
          }
          await Promise.all([...this.#attachments].filter(([, draft]) => draft === unbound.draft).map(([read]) => read));
          if (unbound.deleted || this.#deleted.has(prefix)) return initial;
          if (!unbound.loaded) throw new Error("Could not read the initial conversation draft. Retry draft storage.");
          const waiting = this.#entries.get(target);
          if (waiting && waiting !== unbound) {
            await this.#enqueue(async () => {
              if (this.#deleted.has(prefix)) return;
              await this.#transaction<void>("readwrite", (store) => {
                const value = this.#value(unbound);
                if (value.text || value.images.length) store.put(value, target);
                else store.delete(target);
                store.delete(prefix);
              });
            });
            if (this.#deleted.has(prefix)) return initial;
            // Read the final in-memory value, not the transaction's earlier
            // snapshot: an accepted send may clear it while the move commits.
            // Carry dirty state so bound hydration cannot resurrect that snapshot.
            if (!waiting.textRevision) {
              waiting.draft.text = unbound.draft.text;
              waiting.draft.textVersion = unbound.draft.textVersion;
              waiting.textRevision = unbound.textRevision;
            }
            if (!waiting.imagesRevision) {
              waiting.draft.images = unbound.draft.images;
              waiting.draft.imagesVersion = unbound.draft.imagesVersion;
              waiting.imagesRevision = unbound.imagesRevision;
            }
            for (const alias of unbound.aliases) {
              this.#byDraft.set(alias, waiting);
              waiting.aliases.add(alias);
            }
            for (const alias of waiting.aliases) {
              alias.text = waiting.draft.text;
              alias.textVersion = waiting.draft.textVersion;
              alias.images = waiting.draft.images;
              alias.imagesVersion = waiting.draft.imagesVersion;
            }
            unbound.deleted = true;
            this.#all.delete(unbound);
            this.#entries.delete(prefix);
          } else {
            this.#entries.delete(prefix);
            unbound.previousKeys.add(prefix);
            unbound.key = target;
            this.#entries.set(target, unbound);
            this.#persist(unbound);
          }
        }
        await this.#enqueue(async () => {
          if (this.#deleted.has(prefix)) return;
          await this.#transaction<void>("readwrite", (store) => {
            const read = store.get(prefix);
            read.onsuccess = () => {
              if (!read.result) return;
              const bound = store.get(target);
              bound.onsuccess = () => {
                if (!bound.result) store.put(read.result, target);
                store.delete(prefix);
              };
            };
          });
        });
        return initial;
      }).catch((error) => { this.#firstBindings.delete(prefix); throw error; });
      this.#firstBindings.set(prefix, resolution);
    }
    return resolution;
  }

  trackAttachment(draft: ComposerDraft, read: Promise<void>): void {
    this.#attachments.set(read, draft);
    void read.finally(() => this.#attachments.delete(read));
  }

  async flush(): Promise<void> {
    while (this.#attachments.size) await Promise.all(this.#attachments.keys());
    // A binding deferred by an offline machine moves nothing yet: every draft is saved under its current key.
    await Promise.all([...this.#firstBindings.values()].map((binding) => binding.catch((error) => { if (!(error instanceof DeferredBinding)) throw error; })));
    await Promise.all([...this.#all].map((entry) => entry.ready));
    for (const entry of this.#all) {
      if (entry.deleted) continue;
      if (!entry.loaded) throw new Error(entry.draft.error ?? "Could not read saved drafts.");
      this.#persist(entry);
    }
    await this.retryCleanup();
    // Hydration completions can enqueue writes; drain until the queue stabilizes.
    let queue;
    do { queue = this.#queue; await queue; } while (queue !== this.#queue);
    const failed = [...this.#all].find((entry) => !entry.deleted && (entry.draft.error || entry.draft.attachmentError));
    if (failed) throw new Error(failed.draft.error ?? failed.draft.attachmentError);
    if (this.#cleanupError) throw new Error(this.#cleanupError);
  }

  initCleanup(): void {
    try {
      const saved: unknown = JSON.parse(localStorage.getItem("noli.pending-draft-cleanup") ?? "[]");
      if (!Array.isArray(saved) || saved.some((value) => typeof value !== "string")) throw new Error("Invalid pending draft cleanup record.");
      for (const prefix of saved) { this.#cleanup.add(prefix); this.#deleted.add(prefix); }
      void this.retryCleanup().catch(() => {});
    } catch (error) { this.#reportCleanup(error); }
  }

  #reportCleanup(error: unknown): void {
    this.#cleanupError = `Saved draft cleanup failed: ${error instanceof Error ? error.message : String(error)}`;
    this.cleanupChanged(this.#cleanupError);
  }

  async retryCleanup(): Promise<void> {
    try {
      localStorage.setItem("noli.pending-draft-cleanup", JSON.stringify([...this.#cleanup]));
      for (const prefix of [...this.#cleanup]) {
        await this.#enqueue(() => this.#transaction<void>("readwrite", (store) => {
          const request = store.openCursor(IDBKeyRange.bound(prefix, `${prefix}\uffff`));
          request.onsuccess = () => {
            const cursor = request.result;
            if (!cursor) return;
            cursor.delete(); cursor.continue();
          };
        }));
        this.#cleanup.delete(prefix);
        localStorage.setItem("noli.pending-draft-cleanup", JSON.stringify([...this.#cleanup]));
      }
      this.#cleanupError = null;
      this.cleanupChanged(null);
    } catch (error) { this.#reportCleanup(error); throw error; }
  }
  async deleteThread(machineId: string, threadId: string): Promise<void> {
    const prefix = `${machineId}/${threadId}#`;
    this.#deleted.add(prefix);
    this.#cleanup.add(prefix);
    for (const entry of this.#all) {
      const key = entry.key;
      if (!key.startsWith(prefix)) continue;
      entry.deleted = true;
      this.#entries.delete(key);
    }
    await this.retryCleanup();
  }
}
