// Imported by the bootstrap, so it must stay free of dependencies.

export const ANTIGRAVITY_AUTH_BROWSER_MARKER = "__NOLI_ANTIGRAVITY_AUTH_URL__";
/** Single executables have no `node -e`, so they serve as their own browser helper. */
export const ANTIGRAVITY_BROWSER_HELPER_COMMAND = "__antigravity-browser";

// Exit 0 on EPIPE to prevent browser fallback after cancellation.
export function runAntigravityBrowserHelper(url: string | undefined): void {
  process.stderr
    .on("error", () => process.exit(0))
    .write(`${ANTIGRAVITY_AUTH_BROWSER_MARKER}${JSON.stringify(url)}\n`, () => process.exit(0));
}
