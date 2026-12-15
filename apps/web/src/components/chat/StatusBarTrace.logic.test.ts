import { describe, expect, it } from "vite-plus/test";

import { TRACE_COLUMNS, countNewText, emptyTrace, shiftTrace } from "./StatusBarTrace.logic";

const message = (id: string, text: string, role = "assistant") => ({ id, role, text });

describe("status bar trace", () => {
  it("counts only text streamed since the last look, starting flat mid-stream", () => {
    const lengths = new Map<string, number>();
    expect(countNewText(lengths, [message("a", "already here")], true)).toBe(0);
    expect(countNewText(lengths, [message("a", "already here, and more")], false)).toBe(10);
    // A new reply counts whole; user text never counts.
    expect(
      countNewText(
        lengths,
        [message("a", "already here, and more"), message("u", "hi", "user"), message("b", "new")],
        false,
      ),
    ).toBe(3);
    expect(countNewText(lengths, [message("b", "new")], false)).toBe(0);
    expect([...lengths.keys()]).toEqual(["b"]);
  });

  it("moves one window in at the right and decays to empty after a window per column", () => {
    let levels = shiftTrace(emptyTrace(), 200);
    expect(levels.at(-1)).toBe(4);
    expect(shiftTrace(levels, 1).at(-1)).toBe(1);
    for (let window = 0; window < TRACE_COLUMNS; window++) levels = shiftTrace(levels, 0);
    expect(levels).toEqual(emptyTrace());
  });
});
