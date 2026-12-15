import { afterEach, describe, expect, it, vi } from "vite-plus/test";

import { fetchOpenVsxBytes, openVsxContentUrl } from "./openVsxRegistry";
import type { PackagedTheme } from "./openVsxThemePackage";
import {
  createOpenVsxSession,
  installedOpenVsxVersion,
  openVsxThemeCollection,
  searchOpenVsxThemes,
  type OpenVsxThemeExtension,
} from "./openVsxThemes";
import { getThemeModes } from "./themePalette";

const IDENTITY = { namespace: "Demo", name: "theme", version: "1.0.0" };
const FILES = "https://open-vsx.org/api/Demo/theme/1.0.0/file";
const CONTENT = "https://openvsx.eclipsecontent.org/Demo/theme/1.0.0";

const EXTENSION: OpenVsxThemeExtension = {
  id: "Demo.theme",
  namespace: "Demo",
  extensionName: "theme",
  displayName: "Demo Theme",
  description: "",
  downloadCount: 1,
  version: "1.0.0",
  collectionId: "open-vsx:demo.theme",
  iconUrl: null,
  pageUrl: "https://open-vsx.org/extension/Demo/theme",
  packageUrl: `${CONTENT}/Demo.theme-1.0.0.vsix`,
  checksumUrl: `${CONTENT}/Demo.theme-1.0.0.sha256`,
};

function packaged(label: string, uiTheme: string, background: string): PackagedTheme {
  return {
    label,
    uiTheme,
    sourcePath: `extension/themes/${label.toLowerCase().replaceAll(" ", "-")}.json`,
    colors: { "editor.background": background, "editor.foreground": "#888888" },
    tokenColors: [],
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("Open VSX request policy", () => {
  it("maps registry files to the content host only for the picked release", () => {
    expect(openVsxContentUrl(`${FILES}/icon.png`, IDENTITY)).toBe(`${CONTENT}/icon.png`);
    for (const url of [
      "https://evil.example/api/Demo/theme/1.0.0/file/icon.png",
      "http://open-vsx.org/api/Demo/theme/1.0.0/file/icon.png",
      "https://open-vsx.org/api/Other/theme/1.0.0/file/icon.png",
      "https://open-vsx.org/api/Demo/theme/2.0.0/file/icon.png",
      "https://open-vsx.org/api/Demo/theme/linux-x64/1.0.0/file/icon.png",
      `${FILES}/..%2Ficon.png`,
      `${FILES}/icon.png?redirect=https://evil.example`,
    ]) {
      expect(openVsxContentUrl(url, IDENTITY)).toBeNull();
    }
  });

  it("refuses other origins before contact and never follows redirects or sends credentials", async () => {
    const fetchMock = vi.fn(async () => new Response("ok"));
    vi.stubGlobal("fetch", fetchMock);
    const signal = new AbortController().signal;

    await expect(fetchOpenVsxBytes("https://evil.example/x", 10, signal)).rejects.toMatchObject({
      code: "destination",
    });
    expect(fetchMock).not.toHaveBeenCalled();

    await fetchOpenVsxBytes(`${CONTENT}/icon.png`, 10, signal);
    expect(fetchMock).toHaveBeenCalledWith(
      `${CONTENT}/icon.png`,
      expect.objectContaining({
        credentials: "omit",
        redirect: "error",
        referrerPolicy: "no-referrer",
      }),
    );
    await expect(fetchOpenVsxBytes(`${CONTENT}/icon.png`, 1, signal)).rejects.toMatchObject({
      code: "response-too-large",
    });
  });

  it("searches with one request and nothing per result", async () => {
    const fetchMock = vi.fn(
      async () =>
        new Response(
          JSON.stringify({
            extensions: [
              {
                namespace: "Demo",
                name: "theme",
                version: "1.0.0",
                displayName: "Demo Theme",
                downloadCount: 42,
                files: {
                  download: `${FILES}/Demo.theme-1.0.0.vsix`,
                  sha256: `${FILES}/Demo.theme-1.0.0.sha256`,
                  icon: `${FILES}/icon.png`,
                },
              },
              { namespace: "../x", name: "theme", version: "1.0.0", files: {} },
              {
                namespace: "Other",
                name: "theme",
                version: "1.0.0",
                files: { download: "https://evil.example/a.vsix", sha256: `${FILES}/a.sha256` },
              },
            ],
          }),
        ),
    );
    vi.stubGlobal("fetch", fetchMock);

    const results = await searchOpenVsxThemes("demo", { signal: new AbortController().signal });

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(results).toEqual([
      expect.objectContaining({
        id: "Demo.theme",
        collectionId: "open-vsx:demo.theme",
        downloadCount: 42,
        iconUrl: `${CONTENT}/icon.png`,
        packageUrl: `${CONTENT}/Demo.theme-1.0.0.vsix`,
        checksumUrl: `${CONTENT}/Demo.theme-1.0.0.sha256`,
      }),
    ]);
  });
});

describe("createOpenVsxSession icons", () => {
  it("shows only real raster images, never SVG, whatever the server declares", async () => {
    const png = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0]);
    const svg = new TextEncoder().encode("<svg onload='alert(1)'/>");
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url.endsWith("icon.png")
          ? new Response(png, { headers: { "content-type": "image/svg+xml" } })
          : new Response(svg, { headers: { "content-type": "image/png" } }),
      ),
    );
    const session = new AbortController();
    const icons = createOpenVsxSession(session.signal);
    const card = new AbortController().signal;

    expect(await icons.icon(`${CONTENT}/icon.png`, card)).toMatch(/^blob:/);
    expect(await icons.icon(`${CONTENT}/logo.svg`, card)).toBeNull();
    session.abort();
  });
});

describe("openVsxThemeCollection", () => {
  it("installs every variant with stable ids and the release it came from", () => {
    const themes = openVsxThemeCollection(EXTENSION, [
      packaged("Demo Light", "vs", "#fafafa"),
      packaged("Demo Dark", "vs-dark", "#101010"),
      packaged("Demo Dark Soft", "vs-dark", "#202020"),
      packaged("Demo Contrast", "hc-light", "#000000"),
    ]);
    const again = openVsxThemeCollection({ ...EXTENSION, version: "1.1.0" }, [
      packaged("Demo Light", "vs", "#fafafa"),
      packaged("Demo Dark", "vs-dark", "#101010"),
      packaged("Demo Dark Soft", "vs-dark", "#202020"),
      packaged("Demo Contrast", "hc-light", "#000000"),
    ]);

    expect(themes.map((theme) => theme.id)).toEqual(again.map((theme) => theme.id));
    expect(themes.map((theme) => [theme.label, getThemeModes(theme)])).toEqual([
      ["Demo", ["light", "dark"]],
      ["Demo Dark Soft", ["dark"]],
      // High contrast follows its declared appearance, not its canvas.
      ["Demo Contrast", ["light"]],
    ]);
    expect(themes[0]?.collection).toEqual({
      id: "open-vsx:demo.theme",
      label: "Demo Theme",
      source: { registry: "open-vsx", extension: "Demo.theme", version: "1.0.0" },
    });
    expect(installedOpenVsxVersion(EXTENSION, themes)).toBe("1.0.0");
  });

  it("numbers a label that pairing duplicates without touching ids", () => {
    const themes = openVsxThemeCollection(EXTENSION, [
      packaged("Acme", "vs-dark", "#101010"),
      packaged("Acme Light", "vs", "#fafafa"),
      packaged("Acme Dark", "vs-dark", "#202020"),
    ]);

    expect(themes.map((theme) => theme.label)).toEqual(["Acme", "Acme 2"]);
    expect(themes.every((theme) => theme.id.startsWith("ovx-theme-"))).toBe(true);
    expect(new Set(themes.map((theme) => theme.id)).size).toBe(2);
  });

  it("does not take a matching collection id from a theme file as an install", () => {
    const [theme] = openVsxThemeCollection(EXTENSION, [
      packaged("Demo Dark", "vs-dark", "#101010"),
    ]);
    const imported = { ...theme!, collection: { id: EXTENSION.collectionId, label: "Demo" } };

    expect(installedOpenVsxVersion(EXTENSION, [imported])).toBeNull();
  });
});
