import type { ThreadSummary } from "@melonsmasher/noli-contracts";

/** Summary payloads are JSON values. Object key order is not semantic. */
export function equalValue(left: unknown, right: unknown): boolean {
  if (left === right) return true;
  if (left === null || right === null || typeof left !== "object" || typeof right !== "object") return false;
  if (Array.isArray(left) || Array.isArray(right)) {
    return Array.isArray(left) && Array.isArray(right) && left.length === right.length
      && left.every((value, index) => equalValue(value, right[index]));
  }
  const a = left as Record<string, unknown>, b = right as Record<string, unknown>;
  const keys = Object.keys(a);
  return keys.length === Object.keys(b).length && keys.every(key => Object.hasOwn(b, key) && equalValue(a[key], b[key]));
}

/** Keep the reactive row and unchanged nested values; readers of unrelated
 * fields stay clean. Revisions are updated too, but are not an equality key:
 * activity and cache updates intentionally retain their aggregate revision.
 * Returns whether any field changed. */
export function reconcileThreadSummary(current: ThreadSummary, received: ThreadSummary): boolean {
  const target = current as unknown as Record<string, unknown>;
  const source = received as unknown as Record<string, unknown>;
  let changed = false;
  for (const field of Object.keys(target)) if (!Object.hasOwn(source, field)) { delete target[field]; changed = true; }
  for (const field of Object.keys(source)) {
    if (!equalValue(target[field], source[field])) { target[field] = source[field]; changed = true; }
  }
  return changed;
}
