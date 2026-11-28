<script lang="ts">
  import { flushSync, untrack, type Snippet } from "svelte";
  import { type TimelineRow, RowLayout, type Segment, type Slot, estimateRowHeight, rowGap, rowText } from "@melonsmasher/noli-presentation/timeline";
  import { provideTimelineState } from "$lib/timeline-state";
  import { COPY_GAP, copyGapText } from "$lib/copy-gaps";
  import { provideEntryReveal } from "$lib/entry-reveal.svelte";
  import { turnTarget, type TurnTarget, type TurnNavigation } from "$lib/turn-navigation";

  // Windowed conversation rows. Every loaded row stays in `rows`; only rows
  // near the viewport, plus pinned rows, are mounted. Offscreen rows run no
  // components, so they do no Markdown parsing, highlighting or other work;
  // their space is held by gaps sized from measured (or, until first shown,
  // estimated) heights.
  //
  // Scroll position is kept by an anchor: the row at the top of the viewport
  // and the reader's offset into it. When heights change (a row is first
  // measured, expands, loads an image, reflows after a resize) or rows are
  // prepended, the anchor row stays where the reader saw it. While
  // `following`, the bottom is kept in view instead, like a terminal: only
  // reader input (see `detach`) or an explicit jump stops following, never a
  // scroll offset the engine changed on its own; reaching the bottom again,
  // or Scroll to bottom, resumes it. A following window also holds the rows
  // at the height they were pinned at (see `setFloor`), so a row rewriting
  // its DOM in place cannot give the engine a shorter end to pull it up to.
  let { rows, scroller, visible, following = $bindable(), pinned = null, row, onrender, onfollow, onnavigation }: {
    rows: TimelineRow[];
    scroller: HTMLDivElement | null;
    visible: boolean;
    following: boolean;
    /** A row to keep mounted, such as the current find match. */
    pinned?: string | null;
    row: Snippet<[TimelineRow]>;
    /** Called after mounted rows change, for decorations such as find highlights. */
    onrender?: () => void;
    /** Reports reader detachment and return to the actual bottom. */
    onfollow?: (following: boolean) => void;
    onnavigation?: (navigation: TurnNavigation) => void;
  } = $props();

  /** Pixels mounted beyond each viewport edge, and at most this many rows. */
  const WINDOW = { overscan: 800, maxOutside: 8 };
  /** Half the window: once the reader is nearer the window's edge than this, it is refilled. */
  const REFILL = { overscan: WINDOW.overscan / 2, maxOutside: WINDOW.maxOutside / 2 };
  /** A selection spanning more rows keeps only its ends mounted; copy fills the rest. */
  const SELECTION_ROWS = 200;

  const timeline = provideTimelineState();
  const revealing = provideEntryReveal();
  const layout = new RowLayout();
  let rowsEl = $state<HTMLDivElement | null>(null);
  let widthEl = $state<HTMLDivElement | null>(null);
  // Bumped when measured heights change or the reader scrolls to unmounted rows.
  let version = $state(0);
  // Focus and selection pins are read when the window is next rebuilt (by a
  // scroll, measurement or new rows). They start inside mounted rows, so
  // changing them never needs a rebuild of its own; one would move content
  // under a pointer that is mid-click.
  let focused: string | null = null;
  let selected: Segment[] = [];
  // The reader's position: the row at the viewport top and the offset into
  // it. `lastTop` is the scroll offset it was taken at (or this component
  // last wrote). A different offset means the browser scrolled without a
  // `scroll` event yet (focus scrolled into view, a click scrolled), so the
  // anchor is retaken from the DOM before the window is rebuilt. `explicit`
  // marks an anchor this component must apply (reveal, held position).
  let anchor: { id: string; fromEnd: number; delta: number } | null = null;
  let lastTop = -1;
  let explicit = false;
  let synced: TimelineRow[] | null = null;
  let current: Segment[] = [];
  let targetTop = 0;
  let held: Slot<TimelineRow>[] = [];
  let width = 0;
  // Shown on the previous window build. A hidden (`display: none`) scroller
  // loses its offset, so the first build after being shown again restores the
  // reader's anchor (or the bottom while following) rather than reading it.
  let wasVisible = false;
  let turns: TurnTarget[] = [];
  let publishedTurns: TurnTarget[] | null = null;
  let publishedCurrent = -2;
  // A short final turn cannot always align to the viewport top. Keep the
  // explicitly chosen turn until genuine reader scrolling or following.
  let navigated: string | null = null;

  // Binary search the virtual layout, not the mounted DOM. Scroll events do
  // O(log turns) work and an idle or hidden conversation does none.
  function publishNavigation() {
    if (!scroller || !visible) return;
    if (following || (navigated && layout.indexOf(navigated) < 0)) navigated = null;
    const top = (navigated ? layout.offset(layout.indexOf(navigated)) : scroller.scrollTop - base()) + 2;
    let low = 0, high = turns.length;
    while (low < high) {
      const mid = (low + high) >>> 1;
      if (layout.offset(layout.indexOf(turns[mid]!.id)) <= top) low = mid + 1;
      else high = mid;
    }
    const current = !navigated && scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight <= 1 ? turns.length - 1 : Math.max(0, low - 1);
    if (turns === publishedTurns && current === publishedCurrent) return;
    publishedTurns = turns;
    publishedCurrent = current;
    onnavigation?.({ turns, current });
  }

  const volatile = (id: string) => id.startsWith("draft:");
  const estimator = (list: TimelineRow[], at: number) => (index: number) => estimateRowHeight(list[index]!, at) + rowGap(list[index]!, list[index + 1]);

  /** Offset of the first row within the scrolled content. */
  function base(): number {
    return (rowsEl?.offsetTop ?? 0) + 32;
  }

  function pins(): Segment[] {
    const ranges = [...selected];
    for (const id of [focused, pinned, stepping, ...timeline.held]) {
      const index = id ? layout.indexOf(id) : -1;
      if (index >= 0) ranges.push({ start: index, end: index + 1 });
    }
    return ranges;
  }

  /** Row-space top of the viewport the window is built for. */
  function wantedTop(height: number): number {
    if (follows) return Math.max(0, layout.total - height);
    if (anchor) {
      let index = layout.indexOf(anchor.id);
      // Child pages can renumber rows when earlier output is prepended; the
      // reader's row is then the same distance from the end.
      if (index < 0) index = Math.max(0, Math.min(layout.count - 1, layout.count - anchor.fromEnd));
      return layout.offset(index) + anchor.delta;
    }
    return scroller ? scroller.scrollTop - base() : 0;
  }

  function anchorAt(scrollTop: number, record = true): void {
    if (!layout.count) return;
    const top = scrollTop - base();
    const index = layout.indexAt(top);
    anchor = { id: layout.id(index)!, fromEnd: layout.count - index, delta: top - layout.offset(index) };
    if (record) lastTop = scrollTop;
  }

  /**
   * Rows to mount for a viewport at row-space `top`. A detached reader's
   * rows changed (a delta streamed or a reply arrived below them): the rows
   * mounted above the viewport, `mounted` by id, stay as they were while
   * they still hold half the overscan. Mounting an unmeasured row there
   * would replace its estimate under the reader's anchor and move the
   * offset while they read. Below the viewport top the window is whole.
   */
  function windowAt(top: number, height: number, mounted: string[] | null): Segment[] {
    const whole = layout.segments(top, height, WINDOW, pins());
    if (!mounted || !layout.count) return whole;
    const first = layout.indexAt(top);
    const above: Segment[] = [];
    for (const index of mounted.map((id) => layout.indexOf(id)).filter((index) => index >= 0 && index < first).sort((a, b) => a - b)) {
      const previous = above.at(-1);
      if (previous?.end === index) previous.end++;
      else above.push({ start: index, end: index + 1 });
    }
    const needed = layout.segments(top, height, REFILL)[0]!.start;
    if (needed < first && !above.some((shown) => shown.start <= needed && shown.end >= first)) return whole;
    return layout.segments(top, height, { overscan: 0, maxOutside: 0 }, [...above, ...whole.map((range) => ({ start: Math.max(range.start, first), end: range.end })), ...pins()]);
  }

  const slots = $derived.by(() => {
    version;
    const list = rows;
    const reshown = visible && !wasVisible && synced !== null;
    wasVisible = visible;
    if (!visible && synced) return held;
    if (reshown) { followed = false; explicit = true; }
    // The browser may have scrolled without a `scroll` event yet. Nothing of
    // ours moves the offset outside our own writes and window updates, which
    // the effect below absorbs, so an upward move here is the reader: a
    // selection drag or middle-button autoscroll, a native shortcut, focus
    // scrolled into view. A following reader who left is not followed,
    // unless following has just been asked for (Scroll to bottom), and a
    // detached reader's anchor is retaken against the layout the DOM was
    // built from, before rows change.
    const moved = lastTop >= 0 && !reshown && !!scroller && Math.abs(scroller.scrollTop - lastTop) > 1;
    const left = moved && scroller!.scrollTop < lastTop && scroller!.scrollHeight - scroller!.scrollTop - scroller!.clientHeight > 1;
    // A derived cannot write the bound `following`; the effect commits this
    // departure before it corrects anything.
    departed = following && followed && left;
    follows = following && !departed;
    builtTop = scroller?.scrollTop ?? -1;
    // Only a following window holds the floor. Dropping it before the rows
    // change lets a swap clamp a detached reader as before; the effect
    // below puts that reader back on their anchor.
    if (!follows) setFloor(0);
    if (!follows && !explicit && moved) anchorAt(scroller!.scrollTop, false);
    const listChanged = list !== synced;
    const mounted = listChanged && synced !== null && !follows && !explicit ? current.flatMap(({ start, end }) => Array.from({ length: end - start }, (_, offset) => layout.id(start + offset)!)) : null;
    if (list !== synced) {
      const nextTurns: TurnTarget[] = [];
      // Reuse the existing layout synchronization pass, never scan history on
      // pointer movement or mount hidden rows to discover navigation targets.
      layout.setRows(list.map((entry) => {
        const target = turnTarget(entry);
        if (target) nextTurns.push(target);
        return entry.id;
      }), estimator(list, width || 760), volatile, 140);
      if (nextTurns.length !== turns.length || nextTurns.some((turn, index) => turn.id !== turns[index]!.id || turn.preview !== turns[index]!.preview)) turns = nextTurns;
      synced = list;
    }
    const height = scroller?.clientHeight || 800;
    targetTop = wantedTop(height);
    // Refill overscan only after the reader crosses half its buffer. Small
    // upward gestures and measurements below them must not mount an unknown
    // row above the reader and replace its estimate under their anchor.
    const required = !follows && !listChanged ? layout.segments(targetTop, height, REFILL, pins()) : null;
    const covered = required?.every(range => current.some(shown => shown.start <= range.start && shown.end >= range.end));
    if (!covered) current = windowAt(targetTop, height, mounted);
    if (layout.estimateRanges(current, estimator(list, width || 760))) {
      targetTop = wantedTop(height);
      current = windowAt(targetTop, height, mounted);
    }
    held = layout.slots(list, current);
    return held;
  });

  // Puts the reader where the window was built for: the bottom while
  // following (once per frame, as live deltas can arrive many times per
  // frame), otherwise the anchor row at its previous position, before paint.
  let followFrame = 0;
  function scrollTo(top: number | "end", force = false) {
    if (!scroller) return;
    // Input can move the browser between window construction and this write,
    // before its scroll event. Never overwrite that movement with a stale
    // frame; `force` is for movement known to be ours, or Scroll to bottom.
    if (!force && !explicit && lastTop >= 0 && Math.abs(scroller.scrollTop - lastTop) > 1) {
      scrolled();
      return;
    }
    if (top === "end") {
      setFloor(rowsEnd());
      top = scroller.scrollHeight - scroller.clientHeight;
    }
    if (Math.abs(scroller.scrollTop - top) > 1) scroller.scrollTop = top;
    lastTop = scroller.scrollTop;
    publishNavigation();
  }
  function pinBottom(force = false) {
    scrollTo("end", force);
  }
  // While following, the rows keep at least the height they were pinned at
  // (#333). A row that rewrites its own DOM in place, such as a message
  // re-rendered when the repository's forge links arrive (its code blocks and
  // tables are taken out and put back in wrappers), is briefly shorter, and
  // WebKit can lay out in between: the engine pulls an offset pinned at the
  // end up to that shorter end and reports the scroll once the row is whole
  // again. No row changed size and the timeline wrote nothing, so the scroll
  // reads as the reader leaving, and a thread just opened stops following
  // above its newest rows. Held at their height, the rows have no shorter end
  // to clamp to. Every pin moves the floor to where the rows end now.
  let floor = 0;
  let rowsPadding = -1;
  function setFloor(height: number) {
    if (!rowsEl || Math.abs(height - floor) < 1) return;
    floor = height;
    rowsEl.style.minHeight = height ? `${height}px` : "";
  }
  /** Where the rows end without the floor: the last slot's bottom and the rows' bottom padding. */
  function rowsEnd(): number {
    const last = rowsEl?.lastElementChild;
    if (!rowsEl || !(last instanceof HTMLElement)) return 0;
    if (rowsPadding < 0) rowsPadding = parseFloat(getComputedStyle(rowsEl).paddingBottom) || 0;
    return last.offsetTop + last.offsetHeight + rowsPadding;
  }
  function queueFollow() {
    if (!followFrame) followFrame = requestAnimationFrame(() => {
      followFrame = 0;
      if (following && follows && visible) pinBottom();
    });
  }
  // ResizeObserver callbacks run after layout and before paint; flushing the
  // corrected window there keeps the anchor still in the frame that measured.
  function corrected() {
    version++; flushSync();
  }
  // Whether the current window was built to follow the bottom, and whether
  // the one before it was: starting to follow writes the bottom at once.
  let follows = false;
  let followed = false;
  // The offset when the current window was built, and whether building it
  // found that a following reader had left.
  let builtTop = -1;
  let departed = false;
  $effect(() => {
    slots;
    if (!visible || !scroller) return;
    untrack(() => {
      // Commit a departure first, so no correction below can acknowledge the
      // reader's offset while the timeline still counts as following.
      if (departed) {
        departed = false;
        navigated = null;
        setFollowing(false);
        cancelAnimationFrame(followFrame);
        followFrame = 0;
      }
      // Applying the window can move the offset itself: WebKit lays out while
      // Svelte swaps windowed rows, clamps the offset to the briefly shorter
      // content, and reports that scroll only after the content grew back.
      // No input runs between building the window and here, so any movement
      // since is ours. Absorb it now, before its scroll event looks like the
      // reader leaving: a following reader back to the bottom, a detached one
      // (including one who just left) back to the anchor taken where they were.
      const ours = builtTop >= 0 && Math.abs(scroller!.scrollTop - builtTop) > 1;
      // The floor keeps a following window from clamping, so rows it removed
      // (a fold, a finished reply's draft) leave the end above the floor:
      // pin before paint, as for a clamp.
      if (follows && (!followed || ours || rowsEnd() < floor - 1)) pinBottom(true);
      else if (follows) queueFollow();
      else {
        scrollTo(Math.max(0, base() + targetTop), ours);
        // Its scroll event will be skipped as our own, so retake the anchor
        // here against the rows now mounted; the old one may name a row the
        // swap removed (a finished reply's draft).
        if (ours) anchorAt(scroller!.scrollTop);
      }
      followed = follows;
      explicit = false;
      onrender?.();
      publishNavigation();
    });
  });
  $effect(() => () => cancelAnimationFrame(followFrame));

  // Heights of mounted rows. Hidden rows report zero and are ignored. A
  // following reader is pinned in the frame that measured, before paint.
  const observer = new ResizeObserver((entries) => {
    let changed = false;
    for (const entry of entries) {
      const id = (entry.target as HTMLElement).dataset.rowId;
      const height = entry.borderBoxSize[0]?.blockSize ?? entry.contentRect.height;
      if (id && layout.measure(id, height)) changed = true;
    }
    if (!changed) return;
    corrected();
    if (following && follows && visible) pinBottom();
  });
  $effect(() => () => observer.disconnect());
  function measured(node: HTMLElement) {
    observer.observe(node);
    return { destroy: () => observer.unobserve(node) };
  }

  // A width change reflows every row; mounted rows report their new heights.
  $effect(() => {
    const el = rowsEl;
    const content = widthEl;
    if (!el || !content) return;
    const resize = new ResizeObserver((entries) => {
      const next = entries[0]?.contentRect.width ?? 0;
      if (!next || Math.abs(next - width) < 1) return;
      const first = width === 0;
      width = next;
      if (first) return;
      const mounted = new Set([...el.querySelectorAll<HTMLElement>("[data-row-id]")].map((node) => node.dataset.rowId!));
      layout.resetWidth(mounted, estimator(rows, next), volatile, 140);
      corrected();
    });
    resize.observe(content);
    return () => resize.disconnect();
  });

  // The dock or composer changing height resizes the viewport, not its
  // content; a following reader keeps the bottom in view before paint.
  $effect(() => {
    const el = scroller;
    if (!el) return;
    let height = 0;
    const resize = new ResizeObserver((entries) => {
      const next = entries[0]?.contentRect.height ?? 0;
      if (!next || Math.abs(next - height) < 1) return;
      const first = height === 0;
      height = next;
      if (first || !visible) return;
      corrected();
      if (following && follows) pinBottom(true);
    });
    resize.observe(el);
    return () => resize.disconnect();
  });

  function setFollowing(next: boolean): void {
    if (following === next) return;
    following = next;
    onfollow?.(next);
  }

  // Detach before the browser applies an upward wheel/key/touch default. This
  // also invalidates a follow frame already queued by a delta or measurement.
  function detach(): void {
    if (!visible || !scroller || scroller.scrollTop <= 0) return;
    navigated = null;
    setFollowing(false);
    follows = followed = false;
    cancelAnimationFrame(followFrame);
    followFrame = 0;
    explicit = false;
    anchorAt(scroller.scrollTop);
  }

  function scrolled(): void {
    if (!scroller || !visible || !layout.count) return;
    // Our corrections update lastTop synchronously, before their scroll event.
    if (Math.abs(scroller.scrollTop - lastTop) <= 1) return;
    navigated = null;
    const bottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight <= 1;
    // Our own layout's movement is absorbed before its scroll event (see the
    // window effect), so a following reader moving up without reaching the
    // bottom is the reader, even when no wheel, key or touch input preceded
    // it: a selection drag or middle-button autoscroll, a native shortcut.
    // Moving down without reaching it is content growing: keep the bottom.
    if (following && !bottom) {
      if (scroller.scrollTop > lastTop) { queueFollow(); return; }
      follows = followed = false;
      cancelAnimationFrame(followFrame);
      followFrame = 0;
    }
    // A shrinking layout can clamp an unpinned viewport upward to the bottom.
    // Only a reader moving down may resume following from that state.
    setFollowing(bottom && (following || scroller.scrollTop > lastTop));
    explicit = false;
    anchorAt(scroller.scrollTop);
    publishNavigation();
    const next = layout.segments(scroller.scrollTop - base(), scroller.clientHeight, WINDOW, pins());
    if (next.length !== current.length || next.some((segment, i) => segment.start !== current[i]!.start || segment.end !== current[i]!.end)) untrack(() => version++);
  }

  $effect(() => {
    const el = scroller;
    if (!el) return;
    let touchY: number | null = null;
    // Overflowing tool/code output consumes upward input until its own top.
    // Do not release timeline following when only that inner region scrolls.
    const consumesUp = (target: EventTarget | null): boolean => {
      for (let node = target instanceof Element ? target : null; node && node !== el; node = node.parentElement) {
        if (node.scrollHeight <= node.clientHeight) continue;
        const style = getComputedStyle(node);
        if ((style.overflowY === "auto" || style.overflowY === "scroll") && (node.scrollTop > 0 || style.overscrollBehaviorY !== "auto")) return true;
      }
      return false;
    };
    const wheel = (event: WheelEvent) => { if (event.deltaY < 0 && !consumesUp(event.target)) detach(); };
    const key = (event: KeyboardEvent) => {
      const target = event.target;
      if (!visible || !(target instanceof Element) || (target !== document.body && target !== document.documentElement && !el.contains(target))) return;
      if (event.defaultPrevented || event.altKey || target.closest("input, textarea, select, [contenteditable]:not([contenteditable='false'])")) return;
      // Command+Up (macOS) and Ctrl+Home or Ctrl+Up scroll to the top.
      const up = event.metaKey || event.ctrlKey
        ? event.key === "ArrowUp" || event.key === "Home"
        : event.key === "ArrowUp" || event.key === "PageUp" || event.key === "Home" || (event.shiftKey && (event.key === " " || event.key === "Tab"));
      if (up && (!el.contains(target) || !consumesUp(target))) detach();
    };
    const pointer = (event: PointerEvent) => { if (event.target === el && event.pointerType !== "touch") detach(); };
    const touchStart = (event: TouchEvent) => { touchY = event.touches[0]?.clientY ?? null; };
    const touchMove = (event: TouchEvent) => {
      const next = event.touches[0]?.clientY ?? null;
      if (next !== null && touchY !== null && next > touchY && !consumesUp(event.target)) detach();
      touchY = next;
    };
    el.addEventListener("scroll", scrolled, { passive: true });
    el.addEventListener("wheel", wheel, { passive: true });
    document.addEventListener("keydown", key);
    el.addEventListener("pointerdown", pointer, { passive: true });
    el.addEventListener("touchstart", touchStart, { passive: true });
    el.addEventListener("touchmove", touchMove, { passive: true });
    return () => {
      el.removeEventListener("scroll", scrolled);
      el.removeEventListener("wheel", wheel);
      document.removeEventListener("keydown", key);
      el.removeEventListener("pointerdown", pointer);
      el.removeEventListener("touchstart", touchStart);
      el.removeEventListener("touchmove", touchMove);
    };
  });

  /** A jump is reader intent, including a jump away from a queued follow frame. */
  export function jumpTurn(index: number): void {
    const turn = turns[index];
    if (!turn || !visible) return;
    const at = layout.indexOf(turn.id);
    if (at < 0) return;
    navigated = turn.id;
    setFollowing(false);
    follows = followed = false;
    cancelAnimationFrame(followFrame);
    followFrame = 0;
    anchor = { id: turn.id, fromEnd: layout.count - at, delta: 0 };
    explicit = true;
    untrack(() => version++);
  }

  /**
   * Brings a row into view, centered, and mounts it. `target` may name a
   * point inside the mounted row (pixels from its top), which is then placed
   * a third of the way down the viewport, for rows taller than the viewport.
   */
  export function reveal(id: string, target?: (row: HTMLElement) => number | null): void {
    const index = layout.indexOf(id);
    if (index < 0) return;
    navigated = null;
    const height = scroller?.clientHeight || 800;
    const rowHeight = layout.offset(index + 1) - layout.offset(index);
    anchor = { id, fromEnd: layout.count - index, delta: Math.min(0, (rowHeight - height) / 2) };
    explicit = true;
    // Callers may run inside effects; the window update must not become their dependency.
    untrack(() => { version++; });
    if (!target) return;
    flushSync();
    const row = rowsEl?.querySelector<HTMLElement>(`[data-row-id="${CSS.escape(id)}"]`);
    const point = row ? target(row) : null;
    if (point === null || !anchor) return;
    anchor = { ...anchor, delta: point - height / 3 };
    explicit = true;
    untrack(() => { version++; });
  }

  /** Names the work-log entry the next `reveal` goes to: its group opens and its part mounts (noli#338). */
  export function revealEntry(id: string | null): void {
    revealing.target = id;
  }

  /** Keeps the reader's current row in place across the next row change (such as a prepend). */
  export function hold(): void {
    if (!scroller || !visible) return;
    anchorAt(scroller.scrollTop);
    explicit = true;
  }

  // Focus stays mounted: a focused control never disappears under the reader.
  function onfocusin(event: FocusEvent) {
    focused = (event.target as Element).closest<HTMLElement>("[data-row-id]")?.dataset.rowId ?? null;
  }
  function onfocusout(event: FocusEvent) {
    const next = event.relatedTarget instanceof Element ? event.relatedTarget.closest<HTMLElement>("[data-row-id]")?.dataset.rowId : null;
    if (!next || !rowsEl?.contains(event.relatedTarget as Node)) focused = null;
  }

  // A selection keeps the rows it spans mounted, so it survives scrolling.
  // Very long selections (Select All) keep only their ends; copying fills
  // the unmounted rows between them with their text.
  function rowOf(node: Node | null): number {
    const element = node instanceof Element ? node : node?.parentElement;
    const id = element?.closest<HTMLElement>("[data-row-id]")?.dataset.rowId;
    return id && rowsEl?.contains(element!) ? layout.indexOf(id) : -1;
  }
  $effect(() => {
    const update = () => {
      const selection = document.getSelection();
      let next: Segment[] = [];
      if (selection && !selection.isCollapsed && selection.rangeCount) {
        const ends = [rowOf(selection.anchorNode), rowOf(selection.focusNode)].filter((index) => index >= 0).sort((a, b) => a - b);
        if (ends.length === 2 && ends[1]! - ends[0]! < SELECTION_ROWS) next = [{ start: ends[0]!, end: ends[1]! + 1 }];
        else next = ends.map((index) => ({ start: index, end: index + 1 }));
      }
      if (next.length !== selected.length || next.some((segment, i) => segment.start !== selected[i]!.start || segment.end !== selected[i]!.end)) selected = next;
    };
    document.addEventListener("selectionchange", update);
    return () => document.removeEventListener("selectionchange", update);
  });

  /** Copy of a selection that spans unmounted rows, or unmounted parts of a mounted row (an open work group's list): their text fills the gaps. */
  function oncopy(event: ClipboardEvent) {
    const selection = document.getSelection();
    if (!selection?.rangeCount || !rowsEl || !event.clipboardData) return;
    const range = selection.getRangeAt(0);
    const GAPS = `[data-gap-start], [${COPY_GAP}]`;
    const gaps = [...rowsEl.querySelectorAll<HTMLElement>(GAPS)].filter((gap) => range.intersectsNode(gap));
    if (!gaps.length) return;
    const fragment = range.cloneContents();
    // The clones come in document order, as the live gaps do; inner gaps' text is read from the live element.
    fragment.querySelectorAll<HTMLElement>(GAPS).forEach((gap, index) => {
      const text = gap.dataset.gapStart !== undefined
        ? rows.slice(Number(gap.dataset.gapStart), Number(gap.dataset.gapEnd)).map(rowText).filter(Boolean).join("\n\n")
        : copyGapText(gaps[index]!);
      const block = document.createElement("div");
      block.style.whiteSpace = "pre-wrap";
      block.textContent = text;
      gap.replaceWith(block);
    });
    const holder = document.createElement("div");
    holder.style.cssText = "position:fixed;left:-100000px;top:0;width:800px;white-space:normal";
    holder.append(fragment);
    document.body.append(holder);
    const text = holder.innerText;
    holder.remove();
    event.clipboardData.setData("text/plain", text);
    event.preventDefault();
  }

  // Tab and Shift+Tab move through controls in every loaded row. When the
  // adjacent controls lie past an unmounted gap, the next rows in that
  // direction are mounted one at a time until one has a control; it is
  // focused and scrolled into view. Past the last row, focus continues to
  // the next control outside the conversation (the composer).
  const TABBABLE = "a[href], button:not([disabled]), input:not([disabled]), textarea:not([disabled]), select:not([disabled]), summary, [tabindex]:not([tabindex='-1'])";
  let stepping = $state<string | null>(null);
  function onkeydown(event: KeyboardEvent) {
    if (event.key !== "Tab" || event.altKey || event.ctrlKey || event.metaKey || !rowsEl) return;
    const active = document.activeElement as HTMLElement | null;
    const from = active?.closest<HTMLElement>("[data-row-id]");
    if (!active || !from || !rowsEl.contains(from)) return;
    const back = event.shiftKey;
    const rowControls = (row: Element | null) => [...(row?.querySelectorAll<HTMLElement>(TABBABLE) ?? [])].filter((el) => el.tabIndex >= 0 && el.checkVisibility());
    // Within the focused row, the browser's own order is right.
    const own = rowControls(from);
    const at = own.indexOf(active);
    if (at >= 0 && (back ? at > 0 : at < own.length - 1)) return;
    let index = layout.indexOf(from.dataset.rowId!);
    const step = back ? -1 : 1;
    event.preventDefault();
    // Focus moving up the timeline is the reader leaving the bottom.
    if (back) detach();
    for (index += step; index >= 0 && index < layout.count; index += step) {
      stepping = layout.id(index)!;
      flushSync();
      const controls = rowControls(rowsEl.querySelector(`[data-row-id="${CSS.escape(stepping)}"]`));
      const target = back ? controls.at(-1) : controls[0];
      if (target) {
        target.focus();
        stepping = null;
        return;
      }
    }
    stepping = null;
    const after = (a: Node, b: Node) => !!(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING);
    const outside = [...document.querySelectorAll<HTMLElement>(TABBABLE)].filter((el) => el.tabIndex >= 0 && el.checkVisibility() && !rowsEl!.contains(el));
    (back ? outside.filter((el) => after(el, rowsEl!)).at(-1) : outside.find((el) => after(rowsEl!, el)))?.focus();
  }
</script>

<svelte:document {oncopy} />

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div class="rows" bind:this={rowsEl} {onfocusin} {onfocusout} {onkeydown}>
  <div class="row-content conversation-column row-width" bind:this={widthEl} aria-hidden="true"></div>
  {#each slots as slot (slot.key)}
    {#if slot.kind === "gap"}
      <div class="row-gap" style:height="{slot.height}px" data-gap-start={slot.start} data-gap-end={slot.end} aria-hidden="true"></div>
    {:else}
      <div class="row-slot" style:padding-bottom="{rowGap(slot.row, rows[slot.index + 1])}px" data-row-id={slot.key} use:measured><div class="row-content conversation-column">{@render row(slot.row)}</div></div>
    {/if}
  {/each}
</div>

<style>
  .rows { position: relative; display: flex; flex-direction: column; min-width: 0; padding-top: 32px; padding-bottom: 20px; }
  .row-slot { display: flex; flex-direction: column; min-width: 0; }
  .row-content {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .row-width { position: absolute; height: 0; overflow: hidden; pointer-events: none; }
  .row-gap { flex-shrink: 0; }
</style>
