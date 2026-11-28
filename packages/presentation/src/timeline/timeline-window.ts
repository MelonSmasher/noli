// Windowed conversation layout. The full row list stays in memory; only rows
// near the viewport (plus pinned rows) are mounted, and the space of every
// other row is held by gaps sized from measured or estimated heights.

/** Half-open range of row indexes. */
export type Segment = { start: number; end: number };
export type Slot<T> =
  | { kind: "row"; key: string; index: number; row: T }
  | { kind: "gap"; key: string; start: number; end: number; height: number };

export type WindowOptions = {
  /** Pixels mounted beyond each edge of the viewport. */
  overscan: number;
  /** Most rows mounted beyond each edge of the viewport, whatever their height. */
  maxOutside: number;
};

/** Heights and offsets of every loaded row, measured where mounted and estimated elsewhere. */
export class RowLayout {
  #ids: string[] = [];
  #index = new Map<string, number>();
  #measured = new Map<string, number>();
  #estimated = new Map<string, number>();
  #pending = new Set<string>();
  #heights = new Float64Array(0);
  #prefix = new Float64Array(1);
  #dirty = false;

  /**
   * Replaces the row list. Rows that keep their id keep their measurement or
   * estimate; rows whose content is still changing (`volatile`, such as a
   * streaming draft) are estimated again until measured.
   * Estimate and default heights include each row's content-specific trailing gap.
   */
  setRows(ids: string[], estimate: (index: number) => number, volatile: (id: string) => boolean = () => false, defaultHeight?: number): void {
    const index = new Map<string, number>();
    ids.forEach((id, position) => index.set(id, position));
    for (const id of this.#measured.keys()) if (!index.has(id)) this.#measured.delete(id);
    for (const id of this.#estimated.keys()) if (!index.has(id)) this.#estimated.delete(id);
    for (const id of this.#pending) if (!index.has(id)) this.#pending.delete(id);
    this.#ids = ids;
    this.#index = index;
    this.#heights = new Float64Array(ids.length);
    ids.forEach((id, position) => {
      let height = this.#measured.get(id) ?? (volatile(id) ? undefined : this.#estimated.get(id));
      if (height === undefined) {
        height = defaultHeight ?? estimate(position);
        if (defaultHeight !== undefined) this.#pending.add(id);
        this.#estimated.set(id, height);
      }
      this.#heights[position] = height;
    });
    this.#dirty = true;
  }

  /** Refine only the rows about to mount; anchor correction uses the new offsets. */
  estimateRanges(ranges: readonly Segment[], estimate: (index: number) => number): boolean {
    let changed = false;
    for (const range of ranges) for (let index = range.start; index < range.end; index++) {
      const id = this.#ids[index]!;
      if (!this.#pending.delete(id) || this.#measured.has(id)) continue;
      const height = estimate(index);
      this.#estimated.set(id, height);
      this.#heights[index] = height;
      changed = true;
    }
    this.#dirty ||= changed;
    return changed;
  }

  /** Records a mounted row's height, gap included; true when the layout changed. */
  measure(id: string, height: number): boolean {
    const position = this.#index.get(id);
    if (position === undefined || height <= 0) return false;
    this.#measured.set(id, height);
    if (Math.abs(this.#heights[position]! - height) < 0.5) return false;
    this.#heights[position] = height;
    this.#dirty = true;
    return true;
  }

  /**
   * A width change invalidates heights. Mounted rows (`keep`) keep theirs
   * until they report new ones; every other row is estimated again.
   */
  resetWidth(keep: ReadonlySet<string>, estimate: (index: number) => number, volatile?: (id: string) => boolean, defaultHeight?: number): void {
    for (const id of [...this.#measured.keys()]) if (!keep.has(id)) this.#measured.delete(id);
    this.#estimated.clear();
    this.#pending.clear();
    this.setRows(this.#ids, estimate, volatile, defaultHeight);
  }

  get count(): number { return this.#ids.length; }
  get total(): number { return this.#offsets()[this.#ids.length]!; }
  indexOf(id: string): number { return this.#index.get(id) ?? -1; }
  id(index: number): string | undefined { return this.#ids[index]; }
  /** Top of row `index` (or the end, for `count`). */
  offset(index: number): number { return this.#offsets()[Math.max(0, Math.min(index, this.#ids.length))]!; }

  /** Row containing `y`, clamped to the first or last row; -1 when empty. */
  indexAt(y: number): number {
    const prefix = this.#offsets();
    const count = this.#ids.length;
    if (!count) return -1;
    let low = 0;
    let high = count - 1;
    while (low < high) {
      const mid = (low + high + 1) >> 1;
      if (prefix[mid]! <= y) low = mid;
      else high = mid - 1;
    }
    return low;
  }

  /**
   * Rows to mount for the viewport `[top, top + height)` in row coordinates:
   * every visible row, overscan bounded in pixels and in rows on each side,
   * and any `pinned` ranges, merged in order.
   */
  segments(top: number, height: number, options: WindowOptions, pinned: Iterable<Segment> = []): Segment[] {
    const count = this.#ids.length;
    if (!count) return [];
    const first = this.indexAt(top);
    const last = this.indexAt(top + Math.max(height, 1) - 1);
    const start = Math.max(this.indexAt(top - options.overscan), first - options.maxOutside, 0);
    const end = Math.min(this.indexAt(top + height + options.overscan), last + options.maxOutside, count - 1) + 1;
    const all: Segment[] = [{ start, end }];
    for (const pin of pinned) {
      const clamped = { start: Math.max(0, pin.start), end: Math.min(count, pin.end) };
      if (clamped.end > clamped.start) all.push(clamped);
    }
    all.sort((a, b) => a.start - b.start);
    const merged: Segment[] = [];
    for (const segment of all) {
      const previous = merged.at(-1);
      if (previous && segment.start <= previous.end) previous.end = Math.max(previous.end, segment.end);
      else merged.push({ ...segment });
    }
    return merged;
  }

  /** Mounted rows in order, separated by gaps holding the unmounted rows' space. */
  slots<T extends { id: string }>(rows: readonly T[], segments: readonly Segment[]): Slot<T>[] {
    const slots: Slot<T>[] = [];
    let cursor = 0;
    const gap = (start: number, end: number) => {
      if (end > start) slots.push({ kind: "gap", key: `gap:${rows[start]!.id}`, start, end, height: this.offset(end) - this.offset(start) });
    };
    for (const segment of segments) {
      gap(cursor, segment.start);
      for (let index = segment.start; index < segment.end; index++) slots.push({ kind: "row", key: rows[index]!.id, index, row: rows[index]! });
      cursor = segment.end;
    }
    gap(cursor, rows.length);
    return slots;
  }

  #offsets(): Float64Array {
    if (this.#dirty) {
      const count = this.#ids.length;
      const prefix = new Float64Array(count + 1);
      for (let index = 0; index < count; index++) prefix[index + 1] = prefix[index]! + this.#heights[index]!;
      this.#prefix = prefix;
      this.#dirty = false;
    }
    return this.#prefix;
  }
}

/** Rough rendered height of Markdown source at a content width, before it is ever measured. */
export function estimateTextHeight(text: string, width = 760): number {
  const perLine = Math.max(30, Math.floor(width / 8.2));
  let lines = 0;
  let code = 0;
  let fenced = false;
  for (const line of text.split("\n")) {
    if (/^\s*(```|~~~)/.test(line)) { fenced = !fenced; code += 1; continue; }
    if (fenced) code += 1;
    else lines += Math.max(1, Math.ceil(line.length / perLine));
  }
  return Math.round(lines * 26 + code * 20 + 16);
}
