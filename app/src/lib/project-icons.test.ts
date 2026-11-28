import { describe, expect, test } from "bun:test";
import type { ProjectIconAsset } from "@melonsmasher/noli-contracts";
import { ProjectIconCache, projectIconVariant, type CheckoutIconRecord, type ProjectIconCheckout, type ProjectIconPersistence, type ProjectIconRequest, type RepositoryIconRecord } from "./project-icon-cache";

const sizes = [16, 18, 26, 32, 36, 52, 54, 78];
const asset = (letter: string): ProjectIconAsset => ({
  path: "logo.png", source_hash: letter.repeat(64),
  data_url: `data:image/png;base64,${letter}32`,
  variants: sizes.map(size => ({ size, data_url: `data:image/png;base64,${letter}${size}`, hash: letter.repeat(64) })),
});
const a = asset("a"), b = asset("b"), c = asset("c");
const checkout = (machineId: string, connected = true, repositoryKey: string | null = "repo"): ProjectIconCheckout => ({ machineId, projectId: "p", path: `/${machineId}`, connected, repositoryKey });
const key = (target: ProjectIconCheckout) => JSON.stringify([target.machineId, target.projectId]);
const request = (target: ProjectIconCheckout, fleet: readonly ProjectIconCheckout[] = [target], cssSize = 18, dpr = 1): ProjectIconRequest => ({ ...target, fleet, cssSize, dpr });
class Memory implements ProjectIconPersistence {
  checkouts = new Map<string, CheckoutIconRecord>();
  repositories = new Map<string, RepositoryIconRecord>();
  async loadCheckout(key: string) { return structuredClone(this.checkouts.get(key) ?? null); }
  async loadRepository(key: string) { return structuredClone(this.repositories.get(key) ?? null); }
  async saveCheckout(key: string, record: CheckoutIconRecord) { this.checkouts.set(key, structuredClone(record)); }
  async saveRepository(key: string, record: RepositoryIconRecord | null) {
    if (record) this.repositories.set(key, structuredClone(record));
    else this.repositories.delete(key);
  }
}

// Relays are intentionally background work; explicitly draining their public entry point is deterministic.
async function settle(cache: ProjectIconCache, fleet: readonly ProjectIconCheckout[]) {
  await cache.synchronize(fleet);
}

describe("persistent resized project icons", () => {
  test("selects the smallest variant covering the CSS canvas at the live DPR", () => {
    const expected: Array<[number, number, number]> = [
      [16, 1, 16], [16, 2, 32], [16, 3, 52],
      [18, 1, 18], [18, 2, 36], [18, 3, 54],
      [26, 1, 26], [26, 2, 52], [26, 3, 78],
    ];
    for (const [css, dpr, want] of expected) {
      expect(projectIconVariant(a, css, dpr)).toBe(`data:image/png;base64,a${want}`);
    }
    expect(projectIconVariant(a, 18, 1.25)).toBe("data:image/png;base64,a26");
    expect(projectIconVariant(a, 26, 4)).toBe("data:image/png;base64,a78");
    expect(projectIconVariant(a, 18, Number.NaN)).toBe("data:image/png;base64,a18");
  });

  test("single-flights different badge requests and rechecks hashes after one minute", async () => {
    const memory = new Memory();
    const target = checkout("a");
    let now = 0, reads = 0, current = a;
    const gate = Promise.withResolvers<void>();
    const cache = new ProjectIconCache(memory, async () => { reads++; await gate.promise; return current; }, async () => true, () => now);
    const first = cache.icon(request(target, [target], 16, 2));
    const second = cache.icon(request(target, [target], 26, 3));
    gate.resolve();
    expect(await first).toBe("data:image/png;base64,a32");
    expect(await second).toBe("data:image/png;base64,a78");
    expect(reads).toBe(1);
    current = b;
    now = 59_999;
    expect(await cache.icon(request(target))).toBe("data:image/png;base64,a18");
    expect(reads).toBe(1);
    now = 60_000;
    expect(await cache.icon(request(target))).toBe("data:image/png;base64,b18");
    expect(reads).toBe(2);
    expect(memory.checkouts.get(key(target))?.asset?.variants).toEqual(b.variants);
    expect(memory.repositories.get("repo")?.asset.source_hash).toBe(b.source_hash);
    // Replacement reclaims the previous image's payloads; only the bounded replaces_source_hash guard may name it.
    const persisted = JSON.stringify([...memory.repositories.values(), ...memory.checkouts.values()]);
    for (const size of sizes) expect(persisted).not.toContain(`base64,a${size}"`);
  });

  test("fresh clients restore all variants offline and isolate different checkout authority", async () => {
    const memory = new Memory();
    const first = checkout("a"), second = checkout("b");
    const cache = new ProjectIconCache(memory, async target => target.machineId === "a" ? a : b, async () => false);
    await cache.icon(request(first));
    await cache.icon(request(second));
    let calls = 0;
    const fresh = new ProjectIconCache(memory, async () => { calls++; return c; }, async () => { calls++; return false; });
    expect(await fresh.icon(request({ ...first, connected: false }, [], 26, 3))).toBe("data:image/png;base64,a78");
    expect(await fresh.icon(request({ ...second, connected: false }, [], 16, 2))).toBe("data:image/png;base64,b32");
    expect(await fresh.icon(request(checkout("unseen", false)))).toBe("data:image/png;base64,b18");
    expect(await fresh.icon(request(checkout("no-remote", false, null)))).toBeNull();
    expect(calls).toBe(0);
  });

  test("replicates only same-repository connected projects and retries failures without echoes", async () => {
    const memory = new Memory();
    const source = checkout("source"), peer = checkout("peer"), offline = checkout("offline", false), unrelated = checkout("other", true, "elsewhere");
    let current = a, reads = 0, fail = true;
    const imports: string[] = [];
    const cache = new ProjectIconCache(memory, async target => { reads++; return target.machineId === "source" ? current : memory.checkouts.get(key(target))?.asset ?? null; }, async (target, icon) => {
      imports.push(`${target.machineId}:${icon.source_hash}`);
      if (fail) throw new Error("offline transport");
      return true;
    });
    const fleet = [source, peer, offline, unrelated];
    await cache.icon(request(source, fleet));
    await settle(cache, fleet);
    expect(imports.length).toBeGreaterThan(0);
    expect(imports.every(value => value.startsWith("peer:"))).toBe(true);
    fail = false;
    await settle(cache, fleet);
    const after = imports.length;
    await settle(cache, fleet);
    expect(imports).toHaveLength(after);
    expect(memory.checkouts.get(key(peer))?.replicatedHash).toBe(a.source_hash);
    await cache.icon(request(peer, fleet));
    await settle(cache, fleet);
    expect(memory.repositories.get("repo")?.owner).toBe(key(source));
    expect(imports).toHaveLength(after);
    const reconnected = fleet.map(target => target.machineId === "offline" ? { ...target, connected: true } : target);
    await settle(cache, reconnected);
    expect(imports.at(-1)).toBe(`offline:${a.source_hash}`);
    current = b;
    // A new instance models restart while retaining per-target acknowledgements in durable checkout records.
    const fresh = new ProjectIconCache(memory, async target => target.machineId === "source" ? current : a, async (target, icon) => { imports.push(`${target.machineId}:${icon.source_hash}`); return true; });
    await fresh.icon(request(source, reconnected));
    await settle(fresh, reconnected);
    expect(memory.checkouts.get(key(peer))?.asset?.source_hash).toBe(b.source_hash);
    expect(memory.checkouts.get(key(offline))?.asset?.source_hash).toBe(b.source_hash);
    expect(reads).toBe(2);
  });

  test("authority refusals keep own-source images and do not create relay storms", async () => {
    const memory = new Memory();
    const source = checkout("source"), peer = checkout("peer");
    let imports = 0;
    const cache = new ProjectIconCache(memory, async target => target.machineId === "source" ? a : b, async () => { imports++; return false; });
    await cache.icon(request(peer));
    await cache.icon(request(source, [source, peer]));
    await settle(cache, [source, peer]);
    const after = imports;
    await settle(cache, [source, peer]);
    expect(imports).toBe(after);
    expect(memory.checkouts.get(key(peer))?.asset?.source_hash).toBe(b.source_hash);
    expect(await cache.cached(request(peer))).toBe("data:image/png;base64,b18");
  });

  test("refused removals stay durable and retry once per minute or on reconnect", async () => {
    const memory = new Memory();
    const peer = checkout("peer");
    memory.checkouts.set(key(peer), { ...peer, asset: b, authoritative: true, removal: a, updated: 0 });
    let now = 0, imports = 0, accepted = false;
    const cache = new ProjectIconCache(memory, async () => b, async (_target, icon, replaces, removed) => {
      imports++;
      expect(removed).toBe(true);
      expect(icon.source_hash).toBe(a.source_hash);
      expect(replaces).toBe(a.source_hash);
      return accepted;
    }, () => now);
    await settle(cache, [peer]);
    expect(imports).toBe(1);
    expect(memory.checkouts.get(key(peer))?.removal?.source_hash).toBe(a.source_hash);
    for (let i = 0; i < 3; i++) await settle(cache, [peer]);
    now = 59_999;
    await settle(cache, [peer]);
    expect(imports).toBe(1);
    now = 60_000;
    await settle(cache, [peer]);
    expect(imports).toBe(2);
    expect(memory.checkouts.get(key(peer))?.removal?.source_hash).toBe(a.source_hash);
    accepted = true;
    await settle(cache, [{ ...peer, connected: false }]);
    await settle(cache, [peer]);
    expect(imports).toBe(3);
    expect(memory.checkouts.get(key(peer))?.removal).toBeUndefined();
    expect(memory.checkouts.get(key(peer))?.asset?.source_hash).toBe(b.source_hash);
  });

  test("a fresh client retries a previously refused durable removal", async () => {
    const memory = new Memory();
    const peer = checkout("peer");
    memory.checkouts.set(key(peer), { ...peer, asset: null, authoritative: false, removal: a, updated: 0 });
    const cache = new ProjectIconCache(memory, async () => null, async () => false, () => 0);
    await settle(cache, [peer]);
    let imports = 0;
    const fresh = new ProjectIconCache(memory, async () => null, async (_target, icon, replaces, removed) => {
      imports++;
      expect(removed).toBe(true);
      expect(replaces).toBe(icon.source_hash);
      return true;
    }, () => 0);
    await settle(fresh, [peer]);
    expect(imports).toBe(1);
    expect(memory.checkouts.get(key(peer))?.removal).toBeUndefined();
  });

  test("a refused fallback retries after its target's own source disappears", async () => {
    const memory = new Memory();
    const source = checkout("source"), peer = checkout("peer");
    const fleet = [source, peer];
    let now = 0, own: ProjectIconAsset | null = b;
    const imports: Array<[string, boolean]> = [];
    const cache = new ProjectIconCache(memory, async target => target.machineId === "source" ? a : own, async (_target, icon, _replaces, removed) => {
      imports.push([icon.source_hash, removed]);
      return own === null;
    }, () => now);
    await cache.icon(request(peer));
    await cache.icon(request(source, fleet));
    await settle(cache, fleet);
    expect(imports).toEqual([[a.source_hash, false]]);
    await settle(cache, fleet);
    expect(imports).toHaveLength(1);
    own = null;
    now = 60_000;
    await cache.icon(request(peer, fleet));
    await settle(cache, fleet);
    expect(imports).toEqual([[a.source_hash, false], [b.source_hash, true], [a.source_hash, false]]);
    expect(memory.checkouts.get(key(peer))?.replicatedHash).toBe(a.source_hash);
    expect(await cache.cached(request(peer))).toBe("data:image/png;base64,a18");
    await settle(cache, fleet);
    expect(imports).toHaveLength(3);
  });

  test("refused fallbacks retry at the cadence without acknowledging or overwriting authority", async () => {
    const memory = new Memory();
    const source = checkout("source"), peer = checkout("peer");
    let now = 0, imports = 0;
    const cache = new ProjectIconCache(memory, async target => target.machineId === "source" ? a : b, async () => { imports++; return false; }, () => now);
    await cache.icon(request(peer));
    await cache.icon(request(source, [source, peer]));
    await settle(cache, [source, peer]);
    expect(imports).toBe(1);
    now = 59_999;
    await settle(cache, [source, peer]);
    expect(imports).toBe(1);
    now = 60_000;
    await settle(cache, [source, peer]);
    expect(imports).toBe(2);
    expect(memory.checkouts.get(key(peer))?.asset?.source_hash).toBe(b.source_hash);
    expect(memory.checkouts.get(key(peer))?.replicatedHash).toBeUndefined();
  });

  test("missing sources prune replicas and retry fleet cleanup after restart/reconnect", async () => {
    const memory = new Memory();
    const source = checkout("source"), peer = checkout("peer"), own = checkout("own"), offline = checkout("offline", false);
    let current: ProjectIconAsset | null = a, now = 0;
    const removals: string[] = [];
    const cache = new ProjectIconCache(memory, async target => target.machineId === "own" ? b : current, async (target, icon, replaces, removed) => {
      if (removed) { removals.push(target.machineId); expect(replaces).toBe(a.source_hash); expect(icon.source_hash).toBe(a.source_hash); }
      return target.machineId !== "own";
    }, () => now);
    await cache.icon(request(own));
    const fleet = [source, peer, own, offline];
    await cache.icon(request(source, fleet));
    await settle(cache, fleet);
    current = null;
    now = 60_000;
    expect(await cache.icon(request(source, fleet))).toBeNull();
    await settle(cache, fleet);
    expect(memory.repositories.has("repo")).toBe(false);
    expect(memory.checkouts.get(key(peer))?.asset).toBeNull();
    expect(memory.checkouts.get(key(peer))?.removal).toBeUndefined();
    expect(memory.checkouts.get(key(own))?.asset?.source_hash).toBe(b.source_hash);
    expect(memory.checkouts.get(key(offline))?.removal?.source_hash).toBe(a.source_hash);
    const fresh = new ProjectIconCache(memory, async () => null, async (target, icon, replaces, removed) => {
      expect(removed).toBe(true); expect(replaces).toBe(icon.source_hash); removals.push(target.machineId); return true;
    });
    await settle(fresh, [{ ...offline, connected: true }]);
    expect(removals).toContain("offline");
    expect(memory.checkouts.get(key(offline))?.removal).toBeUndefined();
    expect(JSON.stringify([...memory.repositories.values()])).not.toContain(a.source_hash);
  });

  test("source removal retains a persisted offline authoritative checkout and reassigns its fallback", async () => {
    const memory = new Memory();
    const source = checkout("source"), offline = checkout("offline", false), replica = checkout("replica", false);
    memory.repositories.set("repo", { owner: key(source), asset: a, updated: 0 });
    memory.checkouts.set(key(source), { ...source, asset: a, authoritative: true, updated: 0 });
    memory.checkouts.set(key(offline), { ...offline, asset: a, authoritative: true, updated: 0 });
    memory.checkouts.set(key(replica), { ...replica, asset: a, authoritative: false, replicatedHash: a.source_hash, updated: 0 });
    let now = 0;
    const reads: string[] = [], removals: string[] = [];
    const cache = new ProjectIconCache(memory, async target => { reads.push(target.machineId); return null; }, async (target, _icon, _replaces, removed) => {
      if (removed) removals.push(target.machineId);
      return false;
    }, () => now);
    expect(await cache.icon(request(source, [offline, replica]))).toBeNull();
    await settle(cache, [offline, replica]);
    expect(reads).toEqual(["source"]);
    expect(memory.repositories.get("repo")?.owner).toBe(key(offline));
    expect(memory.repositories.get("repo")?.asset.source_hash).toBe(a.source_hash);
    expect(memory.checkouts.get(key(replica))?.asset?.source_hash).toBe(a.source_hash);
    expect(memory.checkouts.get(key(replica))?.removal).toBeUndefined();
    expect(memory.checkouts.get(key(offline))?.removal).toBeUndefined();
    expect(await cache.cached(request(checkout("unseen", false)))).toBe("data:image/png;base64,a18");
    expect(removals).toEqual([]);
    // Retention lasts until the remaining authoritative checkout itself observes a miss.
    now = 60_000;
    await cache.icon(request({ ...offline, connected: true }, [{ ...source, connected: false }, replica]));
    await settle(cache, [replica]);
    expect(memory.repositories.has("repo")).toBe(false);
    expect(memory.checkouts.get(key(replica))?.asset).toBeNull();
    expect(memory.checkouts.get(key(replica))?.removal?.source_hash).toBe(a.source_hash);
  });

  test("deferred repository removal cannot restore a moved peer's old identity", async () => {
    const started = Promise.withResolvers<void>(), release = Promise.withResolvers<void>();
    class DeferredRemovalMemory extends Memory {
      override async saveRepository(repositoryKey: string, record: RepositoryIconRecord | null) {
        if (record === null) { started.resolve(); await release.promise; }
        await super.saveRepository(repositoryKey, record);
      }
    }
    const memory = new DeferredRemovalMemory();
    const source = checkout("source"), peer = checkout("peer", false);
    const moved = { ...peer, path: "/moved", repositoryKey: "new-repo" };
    memory.repositories.set("repo", { owner: key(source), asset: a, updated: 0 });
    memory.checkouts.set(key(source), { ...source, asset: a, authoritative: true, updated: 0 });
    memory.checkouts.set(key(peer), { ...peer, asset: a, authoritative: false, replicatedHash: a.source_hash, updated: 0 });
    const cache = new ProjectIconCache(memory, async () => null, async () => true);
    const pending = cache.icon(request(source, [peer]));
    await started.promise;
    expect(await cache.cached(request(moved))).toBeNull();
    release.resolve();
    expect(await pending).toBeNull();
    // Drain background work without issuing another identity-mutating checkout request.
    await settle(cache, []);
    expect(memory.checkouts.get(key(peer))?.path).toBe(moved.path);
    expect(memory.checkouts.get(key(peer))?.repositoryKey).toBe(moved.repositoryKey);
    expect(memory.checkouts.get(key(peer))?.removal).toBeUndefined();
    expect(memory.checkouts.get(key(peer))?.asset).toBeUndefined();
  });

  test("deferred repository removal from a superseded source cannot publish peer cleanup", async () => {
    const started = Promise.withResolvers<void>(), release = Promise.withResolvers<void>();
    class DeferredRemovalMemory extends Memory {
      override async saveRepository(repositoryKey: string, record: RepositoryIconRecord | null) {
        if (record === null) { started.resolve(); await release.promise; }
        await super.saveRepository(repositoryKey, record);
      }
    }
    const memory = new DeferredRemovalMemory();
    const source = checkout("source"), peer = checkout("peer", false);
    const moved = { ...source, path: "/moved", repositoryKey: "new-repo" };
    memory.repositories.set("repo", { owner: key(source), asset: a, updated: 0 });
    memory.checkouts.set(key(source), { ...source, asset: a, authoritative: true, updated: 0 });
    memory.checkouts.set(key(peer), { ...peer, asset: a, authoritative: false, replicatedHash: a.source_hash, updated: 0 });
    let imports = 0;
    const cache = new ProjectIconCache(memory, async target => target.repositoryKey === "repo" ? null : b, async () => { imports++; return true; });
    const pending = cache.icon(request(source, [peer]));
    await started.promise;
    expect(await cache.icon(request(moved, []))).toBe("data:image/png;base64,b18");
    release.resolve();
    expect(await pending).toBeNull();
    await settle(cache, [peer]);
    expect(memory.checkouts.get(key(source))?.path).toBe(moved.path);
    expect(memory.checkouts.get(key(source))?.repositoryKey).toBe(moved.repositoryKey);
    expect(memory.checkouts.get(key(source))?.asset?.source_hash).toBe(b.source_hash);
    expect(memory.checkouts.get(key(peer))?.asset?.source_hash).toBe(a.source_hash);
    expect(memory.checkouts.get(key(peer))?.removal).toBeUndefined();
    expect(imports).toBe(0);
  });

  test("acknowledging an already-absent removal unblocks the latest fallback", async () => {
    const memory = new Memory();
    const source = checkout("source", false), peer = checkout("peer");
    memory.repositories.set("repo", { owner: key(source), asset: c, replacesSourceHash: a.source_hash, updated: 0 });
    memory.checkouts.set(key(peer), { ...peer, asset: null, authoritative: false, replicatedHash: a.source_hash, removal: a, updated: 0 });
    let serverShared = b;
    const imports: Array<[string, boolean]> = [];
    const cache = new ProjectIconCache(memory, async () => serverShared, async (_target, icon, replaces, removed) => {
      imports.push([icon.source_hash, removed]);
      if (removed) {
        expect(icon.source_hash).toBe(a.source_hash);
        expect(replaces).toBe(a.source_hash);
        expect(serverShared.source_hash).toBe(b.source_hash);
        return true;
      }
      expect(replaces).toBe(b.source_hash);
      if (replaces !== serverShared.source_hash) return false;
      serverShared = icon;
      return true;
    });
    await settle(cache, [peer]);
    expect(imports).toEqual([[a.source_hash, true], [c.source_hash, false]]);
    expect(serverShared.source_hash).toBe(c.source_hash);
    expect(memory.checkouts.get(key(peer))?.removal).toBeUndefined();
    expect(memory.checkouts.get(key(peer))?.replicatedHash).toBe(c.source_hash);
    expect(await cache.cached(request(peer))).toBe("data:image/png;base64,c18");
  });

  test("a failed post-removal observation persists reconciliation across restart", async () => {
    const memory = new Memory();
    const source = checkout("source", false), peer = checkout("peer");
    memory.repositories.set("repo", { owner: key(source), asset: c, replacesSourceHash: a.source_hash, updated: 0 });
    memory.checkouts.set(key(peer), { ...peer, asset: null, authoritative: false, replicatedHash: a.source_hash, removal: a, updated: 0 });
    let serverShared = b, removals = 0, replacements = 0, reads = 0, fail = true;
    const read = async () => { reads++; if (fail) throw new Error("temporary read failure"); return serverShared; };
    const relay = async (_target: ProjectIconCheckout, icon: ProjectIconAsset, replaces: string | null, removed: boolean) => {
      if (removed) { removals++; expect(replaces).toBe(a.source_hash); return true; }
      replacements++;
      expect(replaces).toBe(b.source_hash);
      if (replaces !== serverShared.source_hash) return false;
      serverShared = icon;
      return true;
    };
    const cache = new ProjectIconCache(memory, read, relay);
    await settle(cache, [peer]);
    expect(removals).toBe(1);
    expect(replacements).toBe(0);
    expect(memory.checkouts.get(key(peer))?.removal).toBeUndefined();
    expect(memory.checkouts.get(key(peer))?.reconcile).toBe(true);
    await settle(cache, [peer]);
    expect(reads).toBe(2);
    expect(removals).toBe(1);
    fail = false;
    const fresh = new ProjectIconCache(memory, read, relay);
    await settle(fresh, [peer]);
    expect(reads).toBe(3);
    expect(replacements).toBe(1);
    expect(serverShared.source_hash).toBe(c.source_hash);
    expect(memory.checkouts.get(key(peer))?.reconcile).toBeUndefined();
    expect(memory.checkouts.get(key(peer))?.replicatedHash).toBe(c.source_hash);
    expect(memory.repositories.get("repo")?.asset.source_hash).toBe(c.source_hash);
  });

  test("a refused observed-hash CAS re-observes the changed server hash at the retry cadence", async () => {
    const memory = new Memory();
    const source = checkout("source", false), peer = checkout("peer"), d = asset("d");
    memory.repositories.set("repo", { owner: key(source), asset: c, replacesSourceHash: a.source_hash, updated: 0 });
    memory.checkouts.set(key(peer), { ...peer, asset: null, authoritative: false, removal: a, updated: 0 });
    let now = 0, serverShared = b, reads = 0;
    const guards: Array<string | null> = [];
    const cache = new ProjectIconCache(memory, async () => { reads++; return serverShared; }, async (_target, icon, replaces, removed) => {
      if (removed) return true;
      guards.push(replaces);
      // Another client replaces B with D after this client's observation but before its CAS.
      if (guards.length === 1) serverShared = d;
      if (replaces !== serverShared.source_hash) return false;
      serverShared = icon;
      return true;
    }, () => now);
    await settle(cache, [peer]);
    expect(guards).toEqual([b.source_hash]);
    expect(serverShared.source_hash).toBe(d.source_hash);
    expect(memory.checkouts.get(key(peer))?.reconcile).toBe(true);
    expect(memory.checkouts.get(key(peer))?.replacementHash).toBeUndefined();
    expect(memory.repositories.get("repo")?.asset.source_hash).toBe(c.source_hash);
    now = 59_999;
    await settle(cache, [peer]);
    expect(reads).toBe(1);
    expect(guards).toHaveLength(1);
    now = 60_000;
    await settle(cache, [peer]);
    expect(reads).toBe(2);
    expect(guards).toEqual([b.source_hash, d.source_hash]);
    expect(serverShared.source_hash).toBe(c.source_hash);
    expect(memory.checkouts.get(key(peer))?.reconcile).toBeUndefined();
    expect(memory.checkouts.get(key(peer))?.replicatedHash).toBe(c.source_hash);
  });

  test("a fresh client re-observes the server after a persisted CAS refusal", async () => {
    const memory = new Memory();
    const source = checkout("source", false), peer = checkout("peer"), d = asset("d");
    memory.repositories.set("repo", { owner: key(source), asset: c, replacesSourceHash: a.source_hash, updated: 0 });
    memory.checkouts.set(key(peer), { ...peer, asset: null, authoritative: false, reconcile: true, updated: 0 });
    let serverShared = b, refusals = 0;
    const first = new ProjectIconCache(memory, async () => serverShared, async (_target, _icon, replaces, removed) => {
      expect(removed).toBe(false);
      expect(replaces).toBe(b.source_hash);
      serverShared = d;
      refusals++;
      return false;
    }, () => 0);
    await settle(first, [peer]);
    expect(refusals).toBe(1);
    expect(memory.checkouts.get(key(peer))?.reconcile).toBe(true);
    expect(memory.checkouts.get(key(peer))?.replacementHash).toBeUndefined();
    let reads = 0, accepted = 0;
    const fresh = new ProjectIconCache(memory, async () => { reads++; return serverShared; }, async (_target, icon, replaces, removed) => {
      expect(removed).toBe(false);
      expect(replaces).toBe(d.source_hash);
      if (replaces !== serverShared.source_hash) return false;
      serverShared = icon;
      accepted++;
      return true;
    }, () => 0);
    await settle(fresh, [peer]);
    expect(reads).toBe(1);
    expect(accepted).toBe(1);
    expect(serverShared.source_hash).toBe(c.source_hash);
    expect(memory.checkouts.get(key(peer))?.reconcile).toBeUndefined();
    expect(memory.checkouts.get(key(peer))?.replicatedHash).toBe(c.source_hash);
  });

  test("post-removal observation never promotes an own-source hash and refusals remain bounded", async () => {
    const memory = new Memory();
    const source = checkout("source", false), peer = checkout("peer");
    memory.repositories.set("repo", { owner: key(source), asset: c, replacesSourceHash: a.source_hash, updated: 0 });
    memory.checkouts.set(key(peer), { ...peer, asset: b, authoritative: true, removal: a, updated: 0 });
    let now = 0, replacements = 0;
    const cache = new ProjectIconCache(memory, async () => b, async (_target, _icon, replaces, removed) => {
      if (removed) return true;
      replacements++;
      expect(replaces).toBe(b.source_hash);
      return false;
    }, () => now);
    await settle(cache, [peer]);
    expect(replacements).toBe(1);
    expect(memory.checkouts.get(key(peer))?.asset?.source_hash).toBe(b.source_hash);
    expect(memory.repositories.get("repo")?.asset.source_hash).toBe(c.source_hash);
    await settle(cache, [peer]);
    expect(replacements).toBe(1);
    now = 60_000;
    await settle(cache, [peer]);
    expect(replacements).toBe(2);
  });

  test("a post-removal observation cannot mutate a moved checkout or relay its old fallback", async () => {
    const memory = new Memory();
    const source = checkout("source", false), peer = checkout("peer");
    const moved = { ...peer, path: "/moved", repositoryKey: "new-repo", connected: false };
    memory.repositories.set("repo", { owner: key(source), asset: c, replacesSourceHash: a.source_hash, updated: 0 });
    memory.checkouts.set(key(peer), { ...peer, asset: null, authoritative: false, removal: a, updated: 0 });
    const started = Promise.withResolvers<void>(), release = Promise.withResolvers<void>();
    let replacements = 0;
    const cache = new ProjectIconCache(memory, async () => { started.resolve(); await release.promise; return b; }, async (_target, _icon, _replaces, removed) => {
      if (!removed) replacements++;
      return true;
    });
    const pending = cache.synchronize([peer]);
    await started.promise;
    expect(await cache.cached(request(moved))).toBeNull();
    release.resolve();
    await pending;
    expect(replacements).toBe(0);
    expect(memory.checkouts.get(key(peer))?.path).toBe(moved.path);
    expect(memory.checkouts.get(key(peer))?.repositoryKey).toBe(moved.repositoryKey);
    expect(memory.checkouts.get(key(peer))?.reconcile).toBeUndefined();
    expect(memory.checkouts.get(key(peer))?.replacementHash).toBeUndefined();
    expect(memory.checkouts.get(key(peer))?.asset).toBeUndefined();
  });

  test("source removal also retains a known authority absent from the current fleet snapshot", async () => {
    const memory = new Memory();
    const source = checkout("source"), other = checkout("other", false);
    memory.repositories.set("repo", { owner: key(source), asset: a, updated: 0 });
    memory.checkouts.set(key(source), { ...source, asset: a, authoritative: true, updated: 0 });
    memory.checkouts.set(key(other), { ...other, asset: a, authoritative: true, updated: 0 });
    const cache = new ProjectIconCache(memory, async () => null, async () => true);
    await cache.cached(request(other));
    await cache.icon(request(source, []));
    expect(memory.repositories.get("repo")?.owner).toBe(key(other));
    expect(memory.repositories.get("repo")?.asset.source_hash).toBe(a.source_hash);
  });

  test("source removal observes an authoritative supplier refreshed while its source read is in flight", async () => {
    const memory = new Memory();
    const source = checkout("source"), supplier = checkout("supplier");
    memory.repositories.set("repo", { owner: key(source), asset: a, updated: 0 });
    memory.checkouts.set(key(source), { ...source, asset: a, authoritative: true, updated: 0 });
    const started = Promise.withResolvers<void>(), release = Promise.withResolvers<void>();
    let imports = 0;
    const cache = new ProjectIconCache(memory, async target => {
      if (target.machineId === "source") { started.resolve(); await release.promise; return null; }
      return a;
    }, async () => { imports++; return true; });
    const pending = cache.icon(request(source, [{ ...supplier, connected: false }]));
    await started.promise;
    expect(await cache.icon(request(supplier, []))).toBe("data:image/png;base64,a18");
    release.resolve();
    expect(await pending).toBeNull();
    await settle(cache, [{ ...supplier, connected: false }]);
    expect(memory.repositories.get("repo")?.owner).toBe(key(supplier));
    expect(memory.repositories.get("repo")?.asset.source_hash).toBe(a.source_hash);
    expect(memory.checkouts.get(key(supplier))?.removal).toBeUndefined();
    expect(imports).toBe(0);
  });

  test("an in-flight refusal after an authoritative miss remains retryable at the cadence", async () => {
    const memory = new Memory();
    const source = checkout("source"), peer = checkout("peer");
    let now = 0, own: ProjectIconAsset | null = b, imports = 0;
    const started = Promise.withResolvers<void>(), release = Promise.withResolvers<void>();
    const cache = new ProjectIconCache(memory, async target => target.machineId === "source" ? a : own, async () => {
      imports++;
      if (imports === 1) { started.resolve(); await release.promise; return false; }
      return true;
    }, () => now);
    await cache.icon(request(peer));
    await cache.icon(request(source, [peer]));
    await started.promise;
    own = null;
    now = 60_000;
    await cache.icon(request(peer, [peer]));
    release.resolve();
    await settle(cache, [peer]);
    expect(imports).toBe(1);
    expect(memory.checkouts.get(key(peer))?.asset).toBeNull();
    now = 119_999;
    await settle(cache, [peer]);
    expect(imports).toBe(1);
    now = 120_000;
    await settle(cache, [peer]);
    expect(imports).toBe(2);
    expect(memory.checkouts.get(key(peer))?.replicatedHash).toBe(a.source_hash);
  });

  test("a refused in-flight removal coalesces its newer replacement without dropping it", async () => {
    const memory = new Memory();
    const source = checkout("source"), peer = checkout("peer");
    memory.checkouts.set(key(peer), { ...peer, removal: a, updated: 0 });
    let current: ProjectIconAsset | null = b, now = 0;
    const started = Promise.withResolvers<void>(), release = Promise.withResolvers<void>();
    const removals: string[] = [];
    const cache = new ProjectIconCache(memory, async () => current, async (_target, icon, _replaces, removed) => {
      expect(removed).toBe(true);
      removals.push(icon.source_hash);
      if (removals.length === 1) { started.resolve(); await release.promise; return false; }
      return true;
    }, () => now);
    const pending = cache.synchronize([peer]);
    await started.promise;
    await cache.icon(request(source, []));
    current = null;
    now = 60_000;
    await cache.icon(request(source, [peer]));
    expect(memory.checkouts.get(key(peer))?.removal?.source_hash).toBe(b.source_hash);
    release.resolve();
    await pending;
    await settle(cache, [peer]);
    expect(removals).toEqual([a.source_hash, b.source_hash]);
    expect(memory.checkouts.get(key(peer))?.removal).toBeUndefined();
  });

  test("transport failures preserve cached images and reconnect forces a source check", async () => {
    const memory = new Memory();
    const target = checkout("source");
    let reads = 0, fail = false;
    const cache = new ProjectIconCache(memory, async () => { reads++; if (fail) throw new Error("unavailable"); return a; }, async () => true);
    await cache.icon(request(target));
    await cache.icon(request({ ...target, connected: false }));
    fail = true;
    expect(await cache.icon(request(target))).toBe("data:image/png;base64,a18");
    expect(reads).toBe(2);
    fail = false;
    expect(await cache.icon(request(target))).toBe("data:image/png;base64,a18");
    expect(reads).toBe(3);
  });

  test("a first-time miss does not erase another checkout's shared source", async () => {
    const memory = new Memory();
    const source = checkout("source"), missing = checkout("missing");
    const cache = new ProjectIconCache(memory, async target => target.machineId === "source" ? a : null, async () => false);
    await cache.icon(request(source));
    expect(await cache.icon(request(missing))).toBeNull();
    expect(memory.repositories.get("repo")?.asset.source_hash).toBe(a.source_hash);
    const fresh = new ProjectIconCache(memory, async () => { throw new Error("offline"); }, async () => false);
    expect(await fresh.icon(request({ ...missing, connected: false }))).toBeNull();
  });

  test("coalesces a hash change behind an in-flight import", async () => {
    const memory = new Memory();
    const source = checkout("source"), peer = checkout("peer");
    const fleet = [source, peer];
    let current = a, now = 0;
    const started = Promise.withResolvers<void>(), release = Promise.withResolvers<void>();
    const hashes: string[] = [];
    const cache = new ProjectIconCache(memory, async () => current, async (_target, icon, replaces, removed) => {
      expect(removed).toBe(false);
      hashes.push(icon.source_hash);
      if (hashes.length === 1) { started.resolve(); await release.promise; }
      else expect(replaces).toBe(a.source_hash);
      return true;
    }, () => now);
    await cache.icon(request(source, fleet));
    await started.promise;
    current = b;
    now = 60_000;
    await cache.icon(request(source, fleet));
    release.resolve();
    await settle(cache, fleet);
    expect(hashes).toEqual([a.source_hash, b.source_hash]);
    expect(memory.checkouts.get(key(peer))?.asset?.source_hash).toBe(b.source_hash);
  });

  test("a refused in-flight fallback does not delay a newer repository hash", async () => {
    const memory = new Memory();
    const source = checkout("source"), peer = checkout("peer");
    let current = a, now = 0;
    const started = Promise.withResolvers<void>(), release = Promise.withResolvers<void>();
    const hashes: string[] = [];
    const cache = new ProjectIconCache(memory, async () => current, async (_target, icon, _replaces, removed) => {
      expect(removed).toBe(false);
      hashes.push(icon.source_hash);
      if (hashes.length === 1) { started.resolve(); await release.promise; return false; }
      return true;
    }, () => now);
    await cache.icon(request(source, [peer]));
    await started.promise;
    current = b;
    now = 60_000;
    await cache.icon(request(source, [peer]));
    release.resolve();
    await settle(cache, [peer]);
    expect(hashes).toEqual([a.source_hash, b.source_hash]);
    expect(memory.checkouts.get(key(peer))?.replicatedHash).toBe(b.source_hash);
  });

  test("an old in-flight import cannot overwrite a checkout that moves away and back", async () => {
    const memory = new Memory();
    const source = checkout("source"), peer = checkout("peer");
    const moved = { ...peer, path: "/moved", repositoryKey: "new-repo", connected: false };
    const returned = { ...peer, connected: false };
    const started = Promise.withResolvers<void>(), release = Promise.withResolvers<void>();
    const cache = new ProjectIconCache(memory, async () => a, async () => {
      started.resolve();
      await release.promise;
      return true;
    });
    await cache.icon(request(source, []));
    const pending = cache.synchronize([peer]);
    await started.promise;
    expect(await cache.cached(request(moved))).toBeNull();
    expect(await cache.cached(request(returned))).toBe("data:image/png;base64,a18");
    release.resolve();
    await pending;
    await settle(cache, [returned]);
    expect(memory.checkouts.get(key(peer))?.path).toBe(peer.path);
    expect(memory.checkouts.get(key(peer))?.repositoryKey).toBe("repo");
    expect(memory.checkouts.get(key(peer))?.asset).toBeUndefined();
    expect(memory.checkouts.get(key(peer))?.replicatedHash).toBeUndefined();
  });

  test("a moved checkout does not reuse an old path's authoritative icon", async () => {
    const memory = new Memory();
    const target = checkout("source", true, null);
    const cache = new ProjectIconCache(memory, async () => a, async () => true);
    await cache.icon(request(target));
    expect(await cache.cached(request({ ...target, path: "/new", connected: false }))).toBeNull();
  });

  test("a superseded icon request cannot restore an obsolete repository identity", async () => {
    const memory = new Memory();
    const old = checkout("source"), moved = { ...old, path: "/moved", repositoryKey: "new-repo" };
    const started = Promise.withResolvers<void>(), release = Promise.withResolvers<void>();
    let reads = 0;
    const cache = new ProjectIconCache(memory, async target => {
      reads++;
      if (target.repositoryKey === "repo") { started.resolve(); await release.promise; return a; }
      return b;
    }, async () => true);
    const pending = cache.icon(request(old));
    await started.promise;
    expect(await cache.icon(request(moved))).toBe("data:image/png;base64,b18");
    release.resolve();
    expect(await pending).toBeNull();
    expect(memory.checkouts.get(key(moved))?.path).toBe("/moved");
    expect(memory.checkouts.get(key(moved))?.repositoryKey).toBe("new-repo");
    expect(memory.checkouts.get(key(moved))?.asset?.source_hash).toBe(b.source_hash);
    expect(memory.repositories.has("repo")).toBe(false);
    expect(await cache.icon(request(moved))).toBe("data:image/png;base64,b18");
    expect(reads).toBe(2);
  });

  test("an old in-flight read cannot overwrite a checkout that moves away and back", async () => {
    const memory = new Memory();
    const original = checkout("source"), moved = { ...original, path: "/moved", repositoryKey: "new-repo" };
    const started = Promise.withResolvers<void>(), release = Promise.withResolvers<void>();
    let reads = 0;
    const cache = new ProjectIconCache(memory, async () => {
      reads++;
      if (reads === 1) { started.resolve(); await release.promise; return a; }
      return reads === 2 ? b : c;
    }, async () => true);
    const pending = cache.icon(request(original));
    await started.promise;
    await cache.icon(request(moved));
    expect(await cache.icon(request(original))).toBe("data:image/png;base64,c18");
    release.resolve();
    expect(await pending).toBeNull();
    expect(memory.checkouts.get(key(original))?.asset?.source_hash).toBe(c.source_hash);
    expect(memory.repositories.get("repo")?.asset.source_hash).toBe(c.source_hash);
    expect(await cache.icon(request(original))).toBe("data:image/png;base64,c18");
    expect(reads).toBe(3);
  });
});
