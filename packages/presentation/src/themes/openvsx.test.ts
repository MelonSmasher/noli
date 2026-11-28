import { describe, expect, test } from "bun:test";
import { strToU8, zipSync } from "fflate";
import { installTheme, searchThemes, type OpenVsxHost, type OpenVsxResponse, type ThemeListing } from "./openvsx";
import { terminalColorsFor } from "./palette";

const API = "https://open-vsx.org/api";
const listing: ThemeListing = {
  id: "acme.night", name: "Night", publisher: "acme", description: "", version: "1.0.0", downloads: 0, icon: null,
  vsix: `${API}/acme/night/1.0.0/file/acme.night-1.0.0.vsix`,
  sha256: `${API}/acme/night/1.0.0/file/acme.night-1.0.0.sha256`,
  variants: ["Night"],
};
const manifest = {
  publisher: "acme", name: "night", version: "1.0.0", license: "MIT",
  contributes: { themes: [{ label: "Night", uiTheme: "vs-dark", path: "./themes/night.json" }] },
};
const nightColors = { "editor.background": "#101010", "editor.foreground": "#e0e0e0" };

/** A .vsix archive; ArrayBuffer-backed (`slice`) so it is a valid fetch body under every lib. */
function vsix(packageJson: object = manifest, colors: object = nightColors): Uint8Array<ArrayBuffer> {
  return zipSync({
    "extension/package.json": strToU8(JSON.stringify(packageJson)),
    "extension/themes/night.json": strToU8(JSON.stringify({ colors })),
    "extension/README.md": strToU8("not unpacked"),
  }).slice();
}

async function hexDigest(bytes: Uint8Array): Promise<string> {
  return [...new Uint8Array(await crypto.subtle.digest("SHA-256", bytes as Uint8Array<ArrayBuffer>))].map((b) => b.toString(16).padStart(2, "0")).join("");
}

/** A response the way React Native's fetch delivers it: no stream, only `arrayBuffer()`. */
function buffered(bytes: Uint8Array, headers: Record<string, string> = {}): OpenVsxResponse {
  return { ok: true, headers: new Headers(headers), arrayBuffer: async () => bytes.slice().buffer };
}

/** A body streamed in chunks with no content-length, recording how far it was read. */
function streamed(chunks: Uint8Array[]) {
  const state = { pulled: 0, cancelled: false };
  const body = new ReadableStream<Uint8Array>({
    pull(controller) {
      const chunk = chunks[state.pulled++];
      if (chunk) controller.enqueue(chunk);
      else controller.close();
    },
    cancel() { state.cancelled = true; },
  }, { highWaterMark: 0 });
  return { response: new Response(body), state };
}

/** An injected host with manual timers, serving `route(url)` and recording every request. */
function fakeHost(route: (url: string) => OpenVsxResponse | Response | undefined) {
  const timers = new Map<number, () => void>();
  const requested: string[] = [];
  let next = 0;
  const host: OpenVsxHost = {
    fetch: async (url, { signal }) => {
      requested.push(url);
      signal.throwIfAborted();
      const response = route(url);
      if (!response) throw new TypeError("network error");
      return response;
    },
    sha256: (bytes) => crypto.subtle.digest("SHA-256", bytes as Uint8Array<ArrayBuffer>),
    setTimeout: (run) => { timers.set(++next, run); return next; },
    clearTimeout: (handle) => { timers.delete(handle as number); },
  };
  return { host, timers, requested };
}

async function serving(packageBytes: Uint8Array<ArrayBuffer>, checksum?: string, stream = true) {
  const sum = checksum ?? `${await hexDigest(packageBytes)}  acme.night-1.0.0.vsix\n`;
  return fakeHost((url) => {
    const bytes = url === listing.vsix ? packageBytes : url === listing.sha256 ? strToU8(sum).slice() : null;
    if (!bytes) return undefined;
    return stream ? new Response(bytes) : buffered(bytes);
  });
}

describe("Open VSX install through an injected host", () => {
  test("installs from a streamed response and clears its deadlines", async () => {
    const { host, timers } = await serving(vsix());
    const theme = await installTheme(host, listing);
    expect(theme.id).toBe("acme.night");
    expect(theme.variants).toEqual([{ label: "Night", appearance: "dark", colors: nightColors }]);
    expect(timers.size).toBe(0);
  });

  test("installs from a fetch without streaming bodies (React Native)", async () => {
    const { host } = await serving(vsix(), undefined, false);
    expect((await installTheme(host, listing)).variants[0]?.colors).toEqual(nightColors);
  });

  test("an installed theme keeps its terminal colors", async () => {
    const terminal = {
      "terminal.ansiBlack": "#000000", "terminal.ansiRed": "#cd3131", "terminal.ansiGreen": "#0dbc79", "terminal.ansiYellow": "#e5e510",
      "terminal.ansiBlue": "#2472c8", "terminal.ansiMagenta": "#bc3fbc", "terminal.ansiCyan": "#11a8cd", "terminal.ansiWhite": "#e5e5e5",
      "terminal.ansiBrightBlack": "#666666", "terminal.ansiBrightRed": "#f14c4c", "terminal.ansiBrightGreen": "#23d18b", "terminal.ansiBrightYellow": "#f5f543",
      "terminal.ansiBrightBlue": "#3b8eea", "terminal.ansiBrightMagenta": "#d670d6", "terminal.ansiBrightCyan": "#29b8db", "terminal.ansiBrightWhite": "#ffffff",
      "terminal.background": "#181818", "terminal.foreground": "#cccccc", "terminalCursor.foreground": "#aeafad",
      "terminalCursor.background": "#000000", "terminal.selectionBackground": "#264f7880",
    };
    const { host } = await serving(vsix(manifest, { ...nightColors, ...terminal, "terminal.border": "#333333" }));
    const [variant] = (await installTheme(host, listing)).variants;
    expect(variant?.colors).toEqual({ ...nightColors, ...terminal });
    const colors = terminalColorsFor(variant!);
    expect(Object.keys(colors)).toHaveLength(21);
    expect(colors).toMatchObject({ black: "#000000", brightWhite: "#ffffff", background: "#181818", foreground: "#cccccc", cursor: "#aeafad", cursorAccent: "#000000", selectionBackground: "#264f7880" });
  });

  test("a package whose bytes do not match the published SHA-256 is rejected", async () => {
    const { host } = await serving(vsix(), `${"0".repeat(64)}  acme.night-1.0.0.vsix`);
    await expect(installTheme(host, listing)).rejects.toThrow("failed its integrity check");
    const malformed = await serving(vsix(), "not-a-digest");
    await expect(installTheme(malformed.host, listing)).rejects.toThrow("failed its integrity check");
  });

  test("a package under a license outside the allowlist is rejected even with a valid checksum", async () => {
    const { host } = await serving(vsix({ ...manifest, license: "GPL-3.0" }));
    await expect(installTheme(host, listing)).rejects.toThrow("supported open-source license");
  });

  test("a stream past the size cap is cancelled mid-read", async () => {
    const { response, state } = streamed([new Uint8Array(200), new Uint8Array(200), new Uint8Array(200)]);
    const { host } = fakeHost((url) => (url === listing.sha256 ? response : url === listing.vsix ? new Response(vsix()) : undefined));
    await expect(installTheme(host, listing)).rejects.toThrow("The package checksum is too large.");
    expect(state.cancelled).toBe(true);
    expect(state.pulled).toBeLessThan(3);
  });

  test("a declared content-length over the cap is refused before the body is read", async () => {
    let read = false;
    const { host } = fakeHost((url) => (url === listing.sha256
      ? { ok: true, headers: new Headers({ "content-length": "257" }), arrayBuffer: async () => { read = true; return new ArrayBuffer(0); } }
      : url === listing.vsix ? new Response(vsix()) : undefined));
    await expect(installTheme(host, listing)).rejects.toThrow("The package checksum is too large.");
    expect(read).toBe(false);
  });

  test("a buffered body past the cap is rejected after the read when no length was declared", async () => {
    const { host } = fakeHost((url) => (url === listing.sha256 ? buffered(new Uint8Array(257)) : url === listing.vsix ? buffered(vsix()) : undefined));
    await expect(installTheme(host, listing)).rejects.toThrow("The package checksum is too large.");
  });

  test("an unanswered request fails with a timeout once the host's deadline fires", async () => {
    const timers = new Map<number, () => void>();
    const host: OpenVsxHost = {
      fetch: (_url, { signal }) => {
        const { promise, reject } = Promise.withResolvers<OpenVsxResponse>();
        signal.addEventListener("abort", () => reject(signal.reason));
        return promise;
      },
      sha256: async () => new Uint8Array(32),
      setTimeout: (run, ms) => { timers.set(ms, run); return ms; },
      clearTimeout: (handle) => { timers.delete(handle as number); },
    };
    const pending = installTheme(host, listing);
    // The package download gets the longer deadline.
    expect([...timers.keys()].sort((a, b) => a - b)).toEqual([10_000, 30_000]);
    timers.get(10_000)!();
    await expect(pending).rejects.toThrow("Open VSX took too long to respond.");
  });

  test("a caller abort rejects with the caller's reason, not a network error", async () => {
    const { host } = fakeHost(() => undefined);
    const controller = new AbortController();
    const reason = new Error("closed");
    controller.abort(reason);
    await expect(installTheme(host, listing, controller.signal)).rejects.toBe(reason);
  });

  test("an unreachable registry is reported as such", async () => {
    const { host } = fakeHost(() => undefined);
    await expect(installTheme(host, listing)).rejects.toThrow("Open VSX is unreachable.");
  });
});

describe("Open VSX search through an injected host", () => {
  const entry = (name: string, files: Record<string, string>) => ({ namespace: "acme", name, version: "1.0.0", files });
  const trustedFiles = (name: string) => ({ download: `${API}/acme/${name}/1.0.0/file/x.vsix`, sha256: `${API}/acme/${name}/1.0.0/file/x.sha256` });
  const json = (value: object) => new Response(JSON.stringify(value));

  test("only open-vsx.org package URLs and allowlisted licenses become listings", async () => {
    const { host, requested } = fakeHost((url) => {
      if (url.startsWith(`${API}/-/search?`)) {
        return json({ extensions: [
          entry("good", trustedFiles("good")),
          entry("offsite", { download: "https://evil.example/x.vsix", sha256: `${API}/acme/offsite/1.0.0/file/x.sha256` }),
          entry("plain", { download: `http://open-vsx.org/api/acme/plain/1.0.0/file/x.vsix`, sha256: `${API}/acme/plain/1.0.0/file/x.sha256` }),
          entry("gpl", trustedFiles("gpl")),
        ] });
      }
      const name = /\/api\/acme\/(\w+)\/1\.0\.0\/file\/package\.json$/.exec(url)?.[1];
      if (!name) return undefined;
      return json({ license: name === "gpl" ? "GPL-3.0" : "MIT", contributes: { themes: [{ label: name, path: "./t.json" }] } });
    });
    const listings = await searchThemes(host, "night", "relevance");
    expect(listings.map((l) => l.id)).toEqual(["acme.good"]);
    expect(requested.every((url) => url.startsWith(`${API}/`))).toBe(true);
    expect(requested.some((url) => url.includes("/offsite/") || url.includes("/plain/"))).toBe(false);
  });
});
