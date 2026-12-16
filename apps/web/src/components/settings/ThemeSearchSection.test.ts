import { describe, expect, it, vi } from "vite-plus/test";

import type { OpenVsxThemeExtension, OpenVsxThemeSort } from "../../openVsxThemes";
import { createThemeSearch, type ThemeSearchView } from "./ThemeSearchSection";

interface Request {
  readonly query: string;
  readonly sortBy: OpenVsxThemeSort | undefined;
  readonly signal: AbortSignal | undefined;
  resolve(results: OpenVsxThemeExtension[]): void;
  reject(cause: unknown): void;
}

function setup() {
  vi.useFakeTimers();
  const requests: Request[] = [];
  const search = (query: string, options: { signal: AbortSignal; sortBy?: OpenVsxThemeSort }) =>
    new Promise<OpenVsxThemeExtension[]>((resolve, reject) => {
      requests.push({ query, sortBy: options.sortBy, signal: options.signal, resolve, reject });
    });
  const view = {
    results: null as ReadonlyArray<OpenVsxThemeExtension> | null,
    error: null as string | null,
    isSearching: false,
  };
  const sink: ThemeSearchView = {
    setResults: (results) => {
      view.results = results;
    },
    setError: (error) => {
      view.error = error;
    },
    setIsSearching: (isSearching) => {
      view.isSearching = isSearching;
    },
  };
  const session = new AbortController();
  const themeSearch = createThemeSearch(sink, session.signal, search);
  return {
    requests,
    view,
    session,
    themeSearch,
    [Symbol.dispose]: () => vi.useRealTimers(),
  };
}

const extension = (displayName: string) => ({ displayName }) as OpenVsxThemeExtension;
const flush = () => vi.advanceTimersByTimeAsync(0);

describe("createThemeSearch", () => {
  it("searches once the typed query settles", async () => {
    using env = setup();
    env.themeSearch.setQuery("dra");
    env.themeSearch.setQuery("dracula ");
    await vi.advanceTimersByTimeAsync(349);
    expect(env.requests).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(1);
    expect(env.requests.map((request) => request.query)).toEqual(["dracula"]);
    expect(env.view.isSearching).toBe(true);

    env.requests[0]!.resolve([extension("Dracula")]);
    await flush();
    expect(env.view.results).toEqual([extension("Dracula")]);
    expect(env.view.isSearching).toBe(false);
  });

  it("cancels a superseded search and keeps its late results off screen", async () => {
    using env = setup();
    env.themeSearch.setQuery("nord");
    await vi.advanceTimersByTimeAsync(350);
    env.themeSearch.setQuery("dracula");
    await vi.advanceTimersByTimeAsync(350);
    expect(env.requests.map((request) => request.query)).toEqual(["nord", "dracula"]);
    expect(env.requests[0]!.signal?.aborted).toBe(true);

    env.requests[0]!.resolve([extension("Nord")]);
    env.requests[1]!.resolve([extension("Dracula")]);
    await flush();
    expect(env.view.results).toEqual([extension("Dracula")]);

    env.session.abort();
    env.themeSearch.setQuery("tokyo");
    await vi.advanceTimersByTimeAsync(1_000);
    expect(env.requests).toHaveLength(2);
  });

  it("drops a response for replaced text even before the new text settles", async () => {
    using env = setup();
    env.themeSearch.setQuery("nord");
    await vi.advanceTimersByTimeAsync(350);
    env.themeSearch.setQuery("dracula");
    expect(env.requests[0]!.signal?.aborted).toBe(true);
    expect(env.view.isSearching).toBe(false);

    env.requests[0]!.resolve([extension("Nord")]);
    await flush();
    expect(env.view.results).toBeNull();

    await vi.advanceTimersByTimeAsync(350);
    expect(env.requests.map((request) => request.query)).toEqual(["nord", "dracula"]);
  });
});
