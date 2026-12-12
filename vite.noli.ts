// Noli's own entries in the root Vite+ config. `vite.config.ts` stays upstream's and spreads these in.

/** Excluded from the root test project only. */
export const NOLI_ROOT_TEST_EXCLUDE = ["evals/**"];

export const NOLI_FMT_IGNORE_PATTERNS = [
  // Byte-for-byte copies of Noli source kept for the port; reformatting would change them.
  ".noli-prototype/reference/**",
  // Auto model's benchmark data, whose signed bytes a digest pins (port plan §6.5).
  "apps/server/src/routing/benchmarks/bundled/**",
];

export const NOLI_LINT_IGNORE_PATTERNS = [
  // The port harness: spikes and checks run by hand or at promotion, not product code.
  ".noli-prototype/**",
];
