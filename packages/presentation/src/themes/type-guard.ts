/** Shared object guard for JSON boundaries in the themes package. Fields still require checks. */
export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
