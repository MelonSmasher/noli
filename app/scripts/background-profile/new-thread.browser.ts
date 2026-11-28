#!/usr/bin/env bun
// The same Chromium suite used by test:browser, with an explicit artifact directory.
import { resolve } from "node:path";
const out = process.argv[2];
if (!out) throw new Error("Usage: bun scripts/background-profile/new-thread.browser.ts <output-directory>");
const processHandle = Bun.spawn(["bun", "test", "./src/lib/new-thread.browser.ts"], {
  cwd: resolve(import.meta.dir, "../.."),
  env: { ...process.env, NOLI_BROWSER_TESTS_REQUIRED: "1", NOLI_BROWSER_SCREENSHOT_DIR: resolve(out) },
  stdout: "inherit", stderr: "inherit",
});
process.exit(await processHandle.exited);
