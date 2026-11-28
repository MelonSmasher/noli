import type { ProjectIconAsset } from "@melonsmasher/noli-contracts";

export interface ProjectIconCheckout {
  machineId: string;
  projectId: string;
  path: string;
  repositoryKey: string | null;
  connected: boolean;
}
export interface ProjectIconRequest extends ProjectIconCheckout {
  cssSize: number;
  dpr: number;
  fleet: readonly ProjectIconCheckout[];
}
export interface CheckoutIconRecord {
  path: string;
  repositoryKey: string | null;
  /** Undefined means this checkout has not been checked; null is an authoritative miss. */
  asset?: ProjectIconAsset | null;
  authoritative?: boolean;
  replicatedHash?: string;
  /** One pending removal per checkout, discarded on acknowledgement or replacement. */
  removal?: ProjectIconAsset;
  /** An acknowledged removal must observe the current server hash before another guarded replacement. */
  reconcile?: boolean;
  replacementHash?: string | null;
  updated: number;
}
export interface RepositoryIconRecord {
  owner: string;
  asset: ProjectIconAsset;
  replacesSourceHash?: string;
  updated: number;
}
export interface ProjectIconPersistence {
  loadCheckout(key: string): Promise<CheckoutIconRecord | null>;
  loadRepository(key: string): Promise<RepositoryIconRecord | null>;
  saveCheckout(key: string, record: CheckoutIconRecord): Promise<void>;
  saveRepository(key: string, record: RepositoryIconRecord | null): Promise<void>;
}

const REFRESH_MS = 60_000;
const MAX_ENTRIES = 512;
const SIZES = new Set([16, 18, 26, 32, 36, 52, 54, 78]);
const HASH = /^[a-f0-9]{64}$/;
const checkoutKey = (checkout: ProjectIconCheckout) => JSON.stringify([checkout.machineId, checkout.projectId]);
const sameCheckout = (record: CheckoutIconRecord, checkout: ProjectIconCheckout) =>
  record.path === checkout.path && record.repositoryKey === checkout.repositoryKey;
const isObject = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null;
const isPng = (value: unknown): value is string => typeof value === "string" && value.startsWith("data:image/png;base64,") && value.length <= 128_000;

/** Storage is untrusted and best effort; only generated, bounded PNG variants are reusable. */
function isAsset(value: unknown): value is ProjectIconAsset {
  if (!isObject(value) || typeof value.path !== "string" || typeof value.source_hash !== "string" || !HASH.test(value.source_hash) || !isPng(value.data_url) || !Array.isArray(value.variants) || value.variants.length !== SIZES.size) return false;
  const sizes = new Set<number>();
  for (const variant of value.variants) {
    if (!isObject(variant) || typeof variant.size !== "number" || !SIZES.has(variant.size) || sizes.has(variant.size) || !isPng(variant.data_url) || typeof variant.hash !== "string" || !HASH.test(variant.hash)) return false;
    sizes.add(variant.size);
  }
  return true;
}
function isCheckout(value: unknown): value is CheckoutIconRecord {
  return isObject(value) && typeof value.path === "string" && (value.repositoryKey === null || typeof value.repositoryKey === "string") && typeof value.updated === "number" && (value.asset === undefined || value.asset === null || isAsset(value.asset)) && (value.authoritative === undefined || typeof value.authoritative === "boolean") && (value.replicatedHash === undefined || typeof value.replicatedHash === "string" && HASH.test(value.replicatedHash)) && (value.removal === undefined || isAsset(value.removal)) && (value.reconcile === undefined || typeof value.reconcile === "boolean") && (value.replacementHash === undefined || value.replacementHash === null || typeof value.replacementHash === "string" && HASH.test(value.replacementHash));
}
function isRepository(value: unknown): value is RepositoryIconRecord {
  return isObject(value) && typeof value.owner === "string" && typeof value.updated === "number" && isAsset(value.asset) && (value.replacesSourceHash === undefined || typeof value.replacesSourceHash === "string" && HASH.test(value.replacesSourceHash));
}

/** Choose a contain canvas large enough for the rendered CSS width at the current DPR. */
export function projectIconVariant(asset: ProjectIconAsset, cssSize: number, dpr: number): string {
  const pixels = Math.ceil(Math.max(1, cssSize) * Math.max(1, Number.isFinite(dpr) ? dpr : 1));
  const variants = [...asset.variants].sort((a, b) => a.size - b.size);
  return (variants.find(variant => variant.size >= pixels) ?? variants.at(-1))?.data_url ?? asset.data_url;
}

let database: Promise<IDBDatabase> | null = null;
function open(): Promise<IDBDatabase> {
  if (typeof indexedDB === "undefined") return Promise.reject(new Error("IndexedDB is unavailable."));
  if (!database) {
    const { promise, resolve, reject } = Promise.withResolvers<IDBDatabase>();
    const request = indexedDB.open("noli-project-icons", 1);
    request.onupgradeneeded = () => {
      for (const name of ["checkouts", "repositories"]) request.result.createObjectStore(name).createIndex("updated", "updated");
    };
    request.onsuccess = () => {
      const db = request.result;
      db.onversionchange = () => { db.close(); database = null; };
      resolve(db);
    };
    request.onerror = () => reject(request.error ?? new Error("Could not open the project icon cache."));
    request.onblocked = () => reject(new Error("The project icon cache is blocked by another window."));
    database = promise.catch(error => { database = null; throw error; });
  }
  return database;
}
async function load<T>(name: string, key: string, valid: (value: unknown) => value is T): Promise<T | null> {
  try {
    const db = await open();
    const { promise, resolve, reject } = Promise.withResolvers<T | null>();
    const transaction = db.transaction(name, "readonly");
    const request = transaction.objectStore(name).get(key);
    transaction.oncomplete = () => resolve(valid(request.result) ? request.result : null);
    transaction.onerror = transaction.onabort = () => reject(transaction.error);
    return await promise;
  } catch { return null; }
}
async function save(name: string, key: string, value: CheckoutIconRecord | RepositoryIconRecord | null): Promise<void> {
  try {
    const db = await open();
    const { promise, resolve, reject } = Promise.withResolvers<void>();
    const transaction = db.transaction(name, "readwrite");
    const store = transaction.objectStore(name);
    if (value === null) store.delete(key);
    else store.put(value, key);
    // Replacing a record drops its old variants atomically. Bound abandoned checkout/repository records too.
    let count = 0;
    const cursor = store.index("updated").openCursor(null, "prev");
    cursor.onsuccess = () => {
      const row = cursor.result;
      if (!row) return;
      if (++count > MAX_ENTRIES) row.delete();
      row.continue();
    };
    transaction.oncomplete = () => resolve();
    transaction.onerror = transaction.onabort = () => reject(transaction.error);
    await promise;
  } catch { /* Servers are authoritative; storage failure must not hide their icons. */ }
}
export const projectIconPersistence: ProjectIconPersistence = {
  loadCheckout: key => load("checkouts", key, isCheckout),
  loadRepository: key => load("repositories", key, isRepository),
  saveCheckout: (key, record) => save("checkouts", key, record),
  saveRepository: (key, record) => save("repositories", key, record),
};

interface CheckoutState {
  record: CheckoutIconRecord;
  pending?: Promise<void>;
  generation: number;
  nextCheck: number;
  online: boolean;
  sourceOnline?: boolean;
  ackHash?: string;
  refused?: { hash: string; removed: boolean; retryAt: number };
  relay?: Promise<void>;
}
interface RepositoryState { record: RepositoryIconRecord | null }

/** No store dependency: badges provide the connected fleet snapshot, and the normal authenticated client does I/O. */
export class ProjectIconCache {
  #checkouts = new Map<string, Promise<CheckoutState>>();
  #repositories = new Map<string, Promise<RepositoryState>>();
  /** Background passes per fleet snapshot: badges sharing a fleet share a pass, plus one trailing pass. */
  #background = new WeakMap<readonly ProjectIconCheckout[], { again: boolean }>();
  #synchronizeInBackground(fleet: readonly ProjectIconCheckout[]): void {
    const running = this.#background.get(fleet);
    if (running) { running.again = true; return; }
    const slot = { again: false };
    this.#background.set(fleet, slot);
    void (async () => {
      try {
        do { slot.again = false; await this.#synchronize(fleet, false); } while (slot.again);
      } finally { this.#background.delete(fleet); }
    })();
  }
  constructor(
    private persistence: ProjectIconPersistence,
    private readIcon: (checkout: ProjectIconCheckout) => Promise<ProjectIconAsset | null>,
    private importIcon: (checkout: ProjectIconCheckout, asset: ProjectIconAsset, replacesSourceHash: string | null, removed: boolean) => Promise<boolean>,
    private now: () => number = Date.now,
  ) {}

  #checkout(checkout: ProjectIconCheckout): Promise<CheckoutState> {
    const key = checkoutKey(checkout);
    let state = this.#checkouts.get(key);
    if (!state) {
      state = this.persistence.loadCheckout(key).then(record => ({ record: record && sameCheckout(record, checkout) ? record : { path: checkout.path, repositoryKey: checkout.repositoryKey, updated: this.now() }, generation: 0, nextCheck: 0, online: false }));
      this.#checkouts.set(key, state);
    }
    return state.then(async value => {
      if (!sameCheckout(value.record, checkout)) {
        // A project id can move to a new physical checkout. Its previous image is not authoritative there.
        value.generation++;
        value.record = { path: checkout.path, repositoryKey: checkout.repositoryKey, updated: this.now() };
        value.nextCheck = 0;
        value.ackHash = undefined;
        value.refused = undefined;
        value.pending = undefined;
        value.relay = undefined;
        value.sourceOnline = false;
        await this.persistence.saveCheckout(key, value.record);
      }
      return value;
    });
  }
  #repository(key: string): Promise<RepositoryState> {
    let state = this.#repositories.get(key);
    if (!state) {
      state = this.persistence.loadRepository(key).then(record => ({ record }));
      this.#repositories.set(key, state);
    }
    return state;
  }
  async cached(request: ProjectIconRequest): Promise<string | null> {
    const state = await this.#checkout(request);
    return this.#cached(request, state, state.generation);
  }
  async #cached(request: ProjectIconRequest, state: CheckoutState, generation: number): Promise<string | null> {
    const shared = request.repositoryKey ? (await this.#repository(request.repositoryKey)).record?.asset : null;
    if (state.generation !== generation || !sameCheckout(state.record, request)) return null;
    const { record } = state;
    const asset = record.authoritative === false && record.asset != null && shared && !record.removal ? shared : record.asset !== undefined ? record.asset : shared;
    return asset ? projectIconVariant(asset, request.cssSize, request.dpr) : null;
  }
  async icon(request: ProjectIconRequest): Promise<string | null> {
    const state = await this.#checkout(request);
    const generation = state.generation;
    if (!sameCheckout(state.record, request)) return null;
    if (request.connected && !state.sourceOnline) state.nextCheck = 0;
    state.sourceOnline = request.connected;
    if (request.connected && (state.pending || state.nextCheck <= this.now())) {
      if (!state.pending) {
        const pending = this.#refresh(request, state, generation).finally(() => { if (state.pending === pending) state.pending = undefined; });
        state.pending = pending;
      }
      await state.pending;
    }
    if (state.generation !== generation || !sameCheckout(state.record, request)) return null;
    this.#synchronizeInBackground(request.fleet);
    return this.#cached(request, state, generation);
  }
  async #refresh(checkout: ProjectIconRequest, state: CheckoutState, generation: number): Promise<void> {
    const key = checkoutKey(checkout);
    try {
      // Capture target identities before any source read or repository write can outlive this fleet snapshot.
      const targets = await Promise.all(checkout.fleet.filter(target => target.repositoryKey === checkout.repositoryKey && checkoutKey(target) !== key).map(async target => {
        const other = await this.#checkout(target);
        return { target, state: other, generation: other.generation };
      }));
      if (state.generation !== generation || !sameCheckout(state.record, checkout)) return;
      const asset = await this.readIcon(checkout);
      if (asset && !isAsset(asset)) throw new Error("Invalid project icon response.");
      if (state.generation !== generation || !sameCheckout(state.record, checkout)) return;
      state.nextCheck = this.now() + REFRESH_MS;
      const previous = state.record.asset;
      const wasReplica = state.record.authoritative === false && state.record.replicatedHash !== undefined;
      const echo = asset && asset.source_hash === state.record.replicatedHash;
      state.record = { ...state.record, asset, authoritative: !!asset && !echo, updated: this.now() };
      if (!asset) {
        state.ackHash = undefined;
        if (previous) state.refused = undefined;
        state.record.replicatedHash = undefined;
      }
      await this.persistence.saveCheckout(key, state.record);
      if (state.generation !== generation || !sameCheckout(state.record, checkout)) return;
      if (checkout.repositoryKey) {
        const repository = await this.#repository(checkout.repositoryKey);
        if (state.generation !== generation || !sameCheckout(state.record, checkout)) return;
        if (asset && !echo && (previous?.source_hash !== asset.source_hash || !repository.record)) {
          repository.record = { owner: key, asset, replacesSourceHash: repository.record?.asset.source_hash, updated: this.now() };
          await this.persistence.saveRepository(checkout.repositoryKey, repository.record);
        } else if (!asset && !wasReplica) {
          const removed = previous ?? (repository.record?.owner === key ? repository.record.asset : null);
          if (removed) {
            // An offline authoritative observation still supplies this hash until that checkout is rechecked.
            const candidates = await Promise.all([...this.#checkouts].map(async ([owner, candidate]) => ({ owner, state: await candidate })));
            if (state.generation !== generation || !sameCheckout(state.record, checkout)) return;
            const supplier = candidates.find(candidate => candidate.owner !== key && candidate.state.record.repositoryKey === checkout.repositoryKey && candidate.state.record.authoritative === true && candidate.state.record.asset?.source_hash === removed.source_hash);
            if (supplier) {
              if (!repository.record || repository.record.asset.source_hash === removed.source_hash) {
                repository.record = { ...repository.record, owner: supplier.owner, asset: supplier.state.record.asset!, updated: this.now() };
                await this.persistence.saveRepository(checkout.repositoryKey, repository.record);
              }
              return;
            }
            if (repository.record?.asset.source_hash === removed.source_hash) {
              repository.record = null;
              await this.persistence.saveRepository(checkout.repositoryKey, null);
            }
            await Promise.all(targets.map(async ({ target, state: other, generation: targetGeneration }) => {
              if (state.generation !== generation || !sameCheckout(state.record, checkout) || other.generation !== targetGeneration || !sameCheckout(other.record, target)) return;
              other.record = { ...other.record, removal: removed, updated: this.now() };
              other.refused = undefined;
              // Preserve a different checkout's own source; remove only known replicas locally.
              if (other.record.replicatedHash === removed.source_hash) {
                if (other.record.asset?.source_hash === removed.source_hash) other.record.asset = null;
                other.record.replicatedHash = undefined;
              }
              await this.persistence.saveCheckout(checkoutKey(target), other.record);
            }));
          }
        }
      }
    } catch {
      // Transient failures preserve the last observation, but reconnect or the next refresh can retry.
      if (state.generation === generation) state.nextCheck = 0;
    }
  }
  async synchronize(fleet: readonly ProjectIconCheckout[]): Promise<void> {
    await this.#synchronize(fleet, true);
  }
  async #synchronize(fleet: readonly ProjectIconCheckout[], updateIdentity: boolean): Promise<void> {
    await Promise.all(fleet.map(async checkout => {
      // Background badge work must not restore an identity captured before an awaited refresh.
      const state = await (updateIdentity ? this.#checkout(checkout) : this.#checkouts.get(checkoutKey(checkout)));
      if (!state) return;
      const generation = state.generation;
      if (!sameCheckout(state.record, checkout)) return;
      if (!checkout.connected) { state.online = false; state.sourceOnline = false; }
      else if (!state.online) { state.ackHash = undefined; state.refused = undefined; state.online = true; }
      if (!checkout.repositoryKey) return;
      const repository = await this.#repository(checkout.repositoryKey);
      if (state.generation !== generation || !sameCheckout(state.record, checkout)) return;
      const shared = repository.record;
      // A replica may use the current repository fallback offline, but never replaces an own-source observation.
      if (shared && !state.record.removal && state.record.authoritative === false && state.record.asset != null && state.record.asset.source_hash !== shared.asset.source_hash) {
        state.record = { ...state.record, asset: shared.asset, updated: this.now() };
        await this.persistence.saveCheckout(checkoutKey(checkout), state.record);
        if (state.generation !== generation || !sameCheckout(state.record, checkout)) return;
      }
      if (!checkout.connected) return;
      if (!state.record.removal && (!shared || shared.owner === checkoutKey(checkout) || state.record.authoritative && state.record.asset?.source_hash === shared.asset.source_hash || state.ackHash === shared.asset.source_hash)) return;
      if (state.relay) { await state.relay; return; }
      const relay = this.#replicate(checkout, state, repository).finally(() => { if (state.relay === relay) state.relay = undefined; });
      state.relay = relay;
      await state.relay;
    }));
  }
  async #replicate(checkout: ProjectIconCheckout, state: CheckoutState, repository: RepositoryState): Promise<void> {
    // Coalesce changed images behind an in-flight predecessor; refusals retry at the normal refresh cadence.
    const generation = state.generation;
    while (checkout.connected && state.generation === generation && sameCheckout(state.record, checkout)) {
      const removal = state.record.removal;
      const shared = repository.record;
      if (!removal && (!shared || state.ackHash === shared.asset.source_hash || shared.owner === checkoutKey(checkout) || state.record.authoritative && state.record.asset?.source_hash === shared.asset.source_hash)) return;
      const asset = removal ?? shared!.asset;
      if (state.refused?.hash === asset.source_hash && state.refused.removed === !!removal && state.refused.retryAt > this.now()) return;
      const previousReplica = state.record.replicatedHash;
      try {
        if (!removal && state.record.reconcile) {
          const observed = await this.readIcon(checkout);
          if (state.generation !== generation || !sameCheckout(state.record, checkout)) return;
          if (observed && !isAsset(observed)) throw new Error("Invalid project icon response.");
          state.record = { ...state.record, replacementHash: observed?.source_hash ?? null, reconcile: undefined, updated: this.now() };
          await this.persistence.saveCheckout(checkoutKey(checkout), state.record);
          if (state.generation !== generation || !sameCheckout(state.record, checkout)) return;
          // The desired hash or removal may have changed during the observation.
          continue;
        }
        const replacement = state.record.replacementHash !== undefined ? state.record.replacementHash : previousReplica ?? shared?.replacesSourceHash ?? null;
        const accepted = await this.importIcon(checkout, asset, removal?.source_hash ?? replacement, !!removal);
        if (state.generation !== generation || !sameCheckout(state.record, checkout)) return;
        if (!accepted) {
          // A refusal is not an acknowledgement, especially for durable pending removals.
          state.refused = { hash: asset.source_hash, removed: !!removal, retryAt: this.now() + REFRESH_MS };
          if (!removal) {
            // A CAS refusal may mean the observed server hash changed; re-observe before retrying.
            state.record = { ...state.record, reconcile: true, replacementHash: undefined, updated: this.now() };
            await this.persistence.saveCheckout(checkoutKey(checkout), state.record);
            if (state.generation !== generation || !sameCheckout(state.record, checkout)) return;
          }
          if (state.record.removal === removal && (removal || repository.record?.asset.source_hash === asset.source_hash)) return;
          continue;
        }
        state.refused = undefined;
        if (removal) {
          if (state.record.removal === removal) state.record.removal = undefined;
          state.ackHash = undefined;
          state.record.reconcile = true;
          state.record.replacementHash = undefined;
          if (state.record.authoritative === false && state.record.asset?.source_hash === removal.source_hash) {
            state.record.asset = null;
            state.record.replicatedHash = undefined;
          }
        } else {
          state.ackHash = asset.source_hash;
          // Replace only a known replica or a miss, never a differing observed checkout source.
          if (state.record.authoritative !== true) { state.record.asset = asset; state.record.authoritative = false; }
          state.record.replicatedHash = asset.source_hash;
          state.record.reconcile = undefined;
          state.record.replacementHash = undefined;
        }
        state.record.updated = this.now();
        await this.persistence.saveCheckout(checkoutKey(checkout), state.record);
      } catch { return; }
      if (!removal && repository.record?.asset.source_hash === asset.source_hash) return;
    }
  }
}
