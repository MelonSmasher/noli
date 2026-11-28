import { sveltekit } from "@sveltejs/kit/vite";
import { defineConfig } from "vite";

const host = process.env.TAURI_DEV_HOST;
const browserTests = process.env.NOLI_BROWSER_TESTS === "1";

export default defineConfig({
  plugins: [sveltekit()],
  // Keep Rust errors visible in the terminal.
  clearScreen: false,
  server: {
    port: 5173,
    strictPort: true,
    host: host || false,
    hmr: host ? { protocol: "ws", host, port: 5174 } : undefined,
    ws: browserTests ? false : undefined,
    // Browser fixtures never edit source. Each test server needs no file watchers.
    watch: browserTests ? null : { ignored: ["**/src-tauri/**"] },
  },
});
