/** The membership operations timeline state needs; a plain `Set<string>` or a host's reactive set both fit. */
export interface IdSet {
  has(id: string): boolean;
  add(id: string): unknown;
  delete(id: string): unknown;
}

/**
 * Presentation state that outlives a windowed row. A long conversation
 * mounts only rows near the viewport, so a row's components are destroyed
 * when it scrolls away. Open disclosures (activity groups and entries, tool
 * cards and raw details, agent exchanges, delivery receipts, errors, shell
 * and result bodies, compaction summaries, input details) are kept here by
 * stable id, so a row scrolled back into view reopens as the reader left it.
 * `held` rows stay mounted while they own something in progress that
 * unmounting would end (a download, an image preview).
 */
export interface TimelineSets<S extends IdSet = IdSet> {
  open: S;
  held: S;
}

/** Getter/setter pair for one disclosure's open state. */
export function disclosure(state: TimelineSets, id: string) {
  return [() => state.open.has(id), (value: boolean) => { if (value) state.open.add(id); else state.open.delete(id); }] as const;
}

/** Keeps the windowed row `rowId` mounted while `held` is true; no row, no change. */
export function holdRowId(state: TimelineSets, rowId: string | undefined, held: boolean): void {
  if (rowId === undefined) return;
  if (held) state.held.add(rowId);
  else state.held.delete(rowId);
}
