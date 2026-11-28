import { expect, test } from "bun:test";
import { formatSize, relativeTime } from "./format";

test("relative time keeps its units and formats older dates like toLocaleDateString", () => {
  const now = Date.UTC(2026, 9, 7, 12);
  const ago = (ms: number) => relativeTime(now - ms, now);
  expect([ago(0), ago(44_000), ago(5 * 60_000), ago(3 * 3_600_000), ago(2 * 86_400_000), ago(3 * 7 * 86_400_000)]).toEqual(["now", "now", "5m", "3h", "2d", "3w"]);
  for (const days of [35, 200, 400, 2000]) {
    const ms = now - days * 86_400_000;
    expect(relativeTime(ms, now)).toBe(new Date(ms).toLocaleDateString(undefined, { month: "short", day: "numeric" }));
  }
});

test("attachment sizes use readable binary units with singular bytes", () => {
  expect(formatSize(0)).toBe("0 bytes");
  expect(formatSize(1)).toBe("1 byte");
  expect(formatSize(1023)).toBe("1023 bytes");
  expect(formatSize(1024)).toBe("1 KiB");
  expect(formatSize(24576)).toBe("24 KiB");
  expect(formatSize(1024 * 1024)).toBe("1 MiB");
  expect(formatSize(1024 * 1024 * 1.5)).toBe(`${(1.5).toLocaleString(undefined, { maximumFractionDigits: 1 })} MiB`);
});
